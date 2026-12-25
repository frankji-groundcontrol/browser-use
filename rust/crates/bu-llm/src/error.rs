//! What a failed model request means for the caller.

use std::{fmt, sync::LazyLock};

use regex::Regex;
use serde_json::Value;

use crate::completion::{CompletionRequest, TokenUsage, ToolChoice};
use crate::message::{ContentPart, MessageContent};
use crate::retry::Retry;
use crate::ConversationMessage;

/// Why a request failed, as far as a caller would act on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmErrorKind {
    /// The rate limit outlasted the retry budget.
    RateLimited,
    /// Quota, credit or a daily limit is used up, or the request alone is over a
    /// per-minute one. Waiting does not help.
    Quota,
    /// The endpoint refused the key.
    Auth,
    /// The request is larger than the model's context window.
    ContextWindow,
    /// The model refused the images in the request.
    ImageRejected,
    /// The model refused [`ToolChoice::Required`]; ask again with `Auto`.
    ToolChoiceRejected,
    /// The reply hit its output limit. The conversation can go on.
    OutputCap,
    /// The reply arrived but holds a tool call that cannot be run. The
    /// conversation can go on.
    InvalidReply,
    /// No answer within the request's time limit.
    Timeout,
    /// The provider was not reached, or the connection broke.
    Transport,
    Other,
}

/// A failed model request. Reach it with `anyhow::Error::downcast_ref`.
///
/// The text already holds the root cause and carries no key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmError {
    pub kind: LlmErrorKind,
    /// The HTTP status, also when the provider reported it inside a 200.
    pub status: Option<u16>,
    /// The provider's own error code.
    pub code: Option<String>,
    /// What a reply that arrived but cannot be used has cost.
    pub usage: Option<TokenUsage>,
    pub(crate) message: String,
    pub(crate) retry: Retry,
}

impl fmt::Display for LlmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LlmError {}

impl From<anyhow::Error> for LlmError {
    fn from(error: anyhow::Error) -> Self {
        error
            .downcast()
            .unwrap_or_else(|error| Self::new(LlmErrorKind::Other, format!("{error:#}")))
    }
}

/// What the request held that a provider may refuse.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Sent {
    pub(crate) images: bool,
    pub(crate) forced_tool: bool,
}

impl From<&CompletionRequest> for Sent {
    fn from(request: &CompletionRequest) -> Self {
        let images = request.messages.iter().any(|message| {
            let content = match message {
                ConversationMessage::Chat(chat) => &chat.content,
                ConversationMessage::Tool { content, .. } => content,
                ConversationMessage::Assistant { .. } => return false,
            };
            matches!(content, MessageContent::Parts(parts)
                if parts.iter().any(|part| matches!(part, ContentPart::ImageUrl { .. })))
        });
        Self {
            images,
            forced_tool: request.tool_choice == ToolChoice::Required,
        }
    }
}

/// Codes of failures inside an HTTP 200 that a second request may not meet.
const TRANSIENT_CODES: [&str; 8] = [
    "server_error",
    "overloaded",
    "overloaded_error",
    "request_timeout",
    "upstream_stream_failed",
    "model_request_failed",
    "service_unavailable",
    "server_is_overloaded",
];
const RATE_LIMIT_CODES: [&str; 3] = [
    "rate_limit_exceeded",
    "rate_limit_error",
    "too_many_requests",
];
const QUOTA_CODES: [&str; 6] = [
    "insufficient_quota",
    "billing_hard_limit_reached",
    "credit_balance_exhausted",
    "organization_spend_limit_exceeded",
    "project_spend_limit_exceeded",
    "organization_usage_limit_exceeded",
];
/// How providers without a code for it word a request over the context window.
const CONTEXT_WINDOW_TEXTS: [&str; 9] = [
    "context_length_exceeded",
    "maximum context length",
    "reduce the length of the messages",
    "exceeds the context window",
    "exceed context limit",
    "prompt is too long",
    "input is too long",
    "input tokens exceeded",
    "input token count",
];

impl LlmError {
    pub(crate) fn new(kind: LlmErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            status: None,
            code: None,
            usage: None,
            message: message.into(),
            retry: Retry::Never,
        }
    }

    pub(crate) fn retrying(self, retry: Retry) -> Self {
        Self { retry, ..self }
    }

    pub(crate) fn costing(self, usage: Option<TokenUsage>) -> Self {
        Self { usage, ..self }
    }

    /// Whether the same request may succeed later: a rate limit, a server error or a
    /// broken connection, whose retries were used up or would have passed the deadline.
    pub fn is_transient(&self) -> bool {
        self.kind == LlmErrorKind::Transport || self.retry != Retry::Never
    }

    /// Reads a provider's error. `status` is the HTTP status of the response, or
    /// `None` for a failure reported inside a 200.
    pub(crate) fn reported(status: Option<u16>, body: &Value, sent: Sent) -> Self {
        let error = error_object(body);
        let code = match &error["code"] {
            Value::Null => error["type"].as_str().map(str::to_owned),
            Value::String(code) => Some(code.clone()),
            other => Some(other.to_string()),
        };
        let is = |codes: &[&str]| {
            [&error["code"], &error["type"]]
                .iter()
                .any(|value| value.as_str().is_some_and(|code| codes.contains(&code)))
        };
        // OpenRouter and others put the HTTP status itself in the code.
        let embedded = || {
            code.as_deref()?
                .parse()
                .ok()
                .filter(|code| (400..600).contains(code))
        };
        let status = status
            .or_else(embedded)
            .or_else(|| is(&RATE_LIMIT_CODES).then_some(429));

        let text = body.to_string().to_lowercase();
        let says = |phrases: &[&str]| phrases.iter().any(|phrase| text.contains(phrase));
        let refused = status.is_none_or(|status| status < 500);
        let kind = if status == Some(402)
            || is_terminal_limit(body)
            || says(&["credit balance is too low"])
        {
            LlmErrorKind::Quota
        } else if status == Some(429) {
            LlmErrorKind::RateLimited
        } else if matches!(status, Some(401 | 403))
            || is(&["invalid_api_key", "authentication_error"])
            || says(&["api_key_invalid"])
        {
            LlmErrorKind::Auth
        } else if says(&CONTEXT_WINDOW_TEXTS) {
            LlmErrorKind::ContextWindow
        } else if refused && sent.forced_tool && says(&["tool_choice", "tool choice", "toolchoice"])
        {
            LlmErrorKind::ToolChoiceRejected
        } else if refused && sent.images && says(&["image"]) {
            LlmErrorKind::ImageRejected
        } else {
            LlmErrorKind::Other
        };
        let retry = match (kind, status) {
            (LlmErrorKind::RateLimited, _) => Retry::RateLimit,
            (LlmErrorKind::Other, Some(408 | 409 | 500..)) => Retry::Transient,
            (LlmErrorKind::Other, None) if is(&TRANSIENT_CODES) => Retry::Once,
            _ => Retry::Never,
        };
        let shown = match error {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        Self {
            kind,
            status,
            code,
            usage: None,
            message: format!("the provider reported a failure: {shown}"),
            retry,
        }
    }

    /// The failure a 200 body or a stream event reports in place of an answer.
    pub(crate) fn inside_200(value: &Value, sent: Sent) -> Option<Self> {
        let response = &value["response"];
        let failed =
            |value: &Value| matches!(value["status"].as_str(), Some("failed" | "cancelled"));
        let event = value["type"].as_str().unwrap_or_default();
        let reported = [
            &value["error"],
            &response["error"],
            &value["choices"][0]["error"],
        ]
        .into_iter()
        .find(|error| !error.is_null());
        let bare =
            event == "error" || event == "response.failed" || failed(value) || failed(response);
        let body = reported.or(bare.then_some(value))?;
        Some(Self::reported(None, body, sent))
    }

    /// A reply that stopped at its output limit or was withheld.
    pub(crate) fn incomplete(reason: &str) -> Self {
        if reason == "content_filter" {
            return Self::new(
                LlmErrorKind::Other,
                "the provider withheld the reply (content_filter)",
            );
        }
        Self::new(
            LlmErrorKind::OutputCap,
            format!("the reply was truncated at the output limit ({reason}); ask for a shorter one or raise BROWSER_USE_LLM_MAX_TOKENS"),
        )
    }
}

/// The error in a body: `{"error": ...}`, a bare object, or a list of either.
fn error_object(body: &Value) -> &Value {
    match body {
        Value::Array(items) => items.first().map_or(body, error_object),
        Value::Object(_) if !body["error"].is_null() => &body["error"],
        _ => body,
    }
}

/// The provider's sentence about an error, for a message of our own to quote.
pub(crate) fn provider_message(body: &Value) -> String {
    let error = error_object(body);
    match error["message"].as_str().or(error.as_str()) {
        Some(text) => text.trim_end_matches('.').to_owned(),
        None => error.to_string(),
    }
}

/// Whether a rate-limit error is one that no wait within a run can lift. Some
/// compatible endpoints omit the quota code, leaving only the message.
fn is_terminal_limit(body: &Value) -> bool {
    static FORWARDED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""(?:code|type)"\s*:\s*"(?:insufficient_quota|billing_hard_limit_reached)""#)
            .expect("valid pattern")
    });
    if let Value::Array(items) = body {
        return items.iter().any(is_terminal_limit);
    }
    let error = error_object(body);
    let coded = [&error["code"], &error["type"]].iter().any(|value| {
        value
            .as_str()
            .is_some_and(|code| QUOTA_CODES.contains(&code))
    });
    // OpenRouter forwards an upstream provider's error as JSON in a string.
    let forwarded = error["metadata"]["raw"]
        .as_str()
        .is_some_and(|raw| FORWARDED.is_match(raw));
    let message = error["message"]
        .as_str()
        .or(error.as_str())
        .unwrap_or_default()
        .to_lowercase();
    coded
        || forwarded
        || message.starts_with("request too large for ")
        || [
            "exceeded your current quota, please check your plan and billing details",
            "requests per day",
            "tokens per day",
            "free-models-per-day",
        ]
        .iter()
        .any(|phrase| message.contains(phrase))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kind(status: u16, body: Value, sent: Sent) -> LlmErrorKind {
        LlmError::reported(Some(status), &body, sent).kind
    }

    #[test]
    fn rejections_are_told_apart_by_what_the_caller_can_do() {
        let plain = Sent::default();
        let images = Sent {
            images: true,
            ..plain
        };
        let forced = Sent {
            forced_tool: true,
            ..plain
        };
        let said = |message: &str| json!({"error": {"message": message}});
        for (status, message, sent, expected) in [
            (402, "pay", plain, LlmErrorKind::Quota),
            (
                400,
                "Your credit balance is too low to access the API",
                plain,
                LlmErrorKind::Quota,
            ),
            (401, "no", plain, LlmErrorKind::Auth),
            (403, "no", plain, LlmErrorKind::Auth),
            (
                400,
                "This model's maximum context length is 8192 tokens",
                plain,
                LlmErrorKind::ContextWindow,
            ),
            (
                400,
                "prompt is too long: 210000 tokens > 200000 maximum",
                images,
                LlmErrorKind::ContextWindow,
            ),
            (
                400,
                "Thinking may not be enabled when tool_choice forces tool use.",
                forced,
                LlmErrorKind::ToolChoiceRejected,
            ),
            (
                400,
                "Thinking may not be enabled when tool_choice forces tool use.",
                plain,
                LlmErrorKind::Other,
            ),
            (
                400,
                "This model does not support image input",
                images,
                LlmErrorKind::ImageRejected,
            ),
            (
                400,
                "This model does not support image input",
                plain,
                LlmErrorKind::Other,
            ),
            // Its body names the x-ratelimit-limit-input-images header.
            (
                429,
                "busy: x-ratelimit-limit-input-images",
                images,
                LlmErrorKind::RateLimited,
            ),
            (503, "image service down", images, LlmErrorKind::Other),
        ] {
            assert_eq!(
                kind(status, said(message), sent),
                expected,
                "{status} {message}"
            );
        }
        let code = json!({"error": {"code": "context_length_exceeded", "message": "no"}});
        assert_eq!(kind(400, code, plain), LlmErrorKind::ContextWindow);
    }

    #[test]
    fn a_null_error_in_a_200_is_not_a_failure() {
        let sent = Sent::default();
        for body in [
            json!({"error": null, "status": "completed"}),
            json!({"type": "response.completed", "response": {"status": "completed", "error": null}}),
            json!({"choices": [{"delta": {}}], "error": null}),
        ] {
            assert_eq!(LlmError::inside_200(&body, sent), None, "{body}");
        }
        let error =
            LlmError::inside_200(&json!({"status": "cancelled", "error": null}), sent).unwrap();
        assert_eq!(
            (error.kind, error.retry),
            (LlmErrorKind::Other, Retry::Never)
        );
        let error =
            LlmError::inside_200(&json!({"error": {"code": "503", "message": "x"}}), sent).unwrap();
        assert_eq!((error.status, error.retry), (Some(503), Retry::Transient));
    }
}
