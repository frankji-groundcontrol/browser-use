//! HTTP LLM client: one retry/fallback loop for every call and wire format.
//!
//! Transport concerns (time limits, retries, wrong-route recovery, error text)
//! are identical across protocols, so they live here once. Bodies are built and
//! read in the protocol modules.

use std::{
    collections::HashSet,
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result};
use reqwest::{header::HeaderMap, StatusCode};
use serde_json::{json, Value};
use tokio::time::timeout_at;

use crate::anthropic::ANTHROPIC_VERSION;
use crate::completion::{self, Completion, CompletionRequest};
use crate::config::{LlmApi, LlmConfig};
use crate::error::{provider_message, LlmError, LlmErrorKind, Sent};
use crate::message::ChatMessage;
use crate::responses;
use crate::retry::{jitter, Budget, Retry, MAX_ATTEMPTS};
use crate::scrub::scrub;
use crate::stream::{SseDecoder, StreamEvent, StreamState};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one request may take to answer, or to start streaming its answer.
pub(crate) const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);
/// How long a streamed answer may take in all while its events flow. Cutting one
/// that is still arriving pays for it twice.
pub(crate) const STREAM_TIMEOUT: Duration = Duration::from_secs(930);

/// Asynchronous LLM client over an OpenAI or Anthropic HTTP API.
#[derive(Debug, Clone)]
pub struct LlmClient {
    http: reqwest::Client,
    config: LlmConfig,
    answer_timeout: Duration,
    stream_timeout: Duration,
    /// Reasoning this provider could not read back, left out of later requests too.
    unreadable: Arc<Mutex<HashSet<String>>>,
}

/// Why one HTTP request brought no answer.
enum Failure {
    /// The endpoint has no such route: a 404, or an HTML landing page, which is how
    /// gateways answer a wrong root.
    NoRoute(String),
    Failed(LlmError, HeaderMap),
}

impl From<LlmError> for Failure {
    fn from(error: LlmError) -> Self {
        Self::Failed(error, HeaderMap::new())
    }
}

/// One request's time limits.
pub(crate) struct Clock {
    started: Instant,
    deadline: Option<Instant>,
}

impl Clock {
    pub(crate) fn start(deadline: Option<Instant>) -> Self {
        Self {
            started: Instant::now(),
            deadline,
        }
    }

    pub(crate) fn end_after(&self, limit: Duration) -> Instant {
        let end = self.started + limit;
        self.deadline.map_or(end, |deadline| end.min(deadline))
    }

    pub(crate) async fn until<T>(
        &self,
        end: Instant,
        work: impl Future<Output = T>,
    ) -> Result<T, LlmError> {
        timeout_at(end.into(), work).await.map_err(|_| {
            let waited = end.saturating_duration_since(self.started).as_secs_f64();
            LlmError::new(
                LlmErrorKind::Timeout,
                format!("The model request got no answer within {waited:.1} s."),
            )
        })
    }
}

impl LlmClient {
    /// Creates a client from explicit configuration.
    pub fn new(config: LlmConfig) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            // Only `Authorization` is dropped on the way to another host, not
            // `x-api-key`, and a 307 resends the page content too (GHSA-565j).
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("failed to build HTTP client")?;
        Ok(Self {
            http,
            config,
            answer_timeout: ANSWER_TIMEOUT,
            stream_timeout: STREAM_TIMEOUT,
            unreadable: Arc::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn set_timeouts(&mut self, answer: Duration, stream: Duration) {
        (self.answer_timeout, self.stream_timeout) = (answer, stream);
    }

    /// The configuration this client will use.
    pub fn config(&self) -> &LlmConfig {
        &self.config
    }

    /// Sends chat messages and returns the assistant text.
    pub async fn chat(&self, messages: Vec<ChatMessage>) -> Result<String> {
        Ok(self.complete(messages.into()).await?.text)
    }

    /// Sends a typed completion request, retaining tool calls and token usage.
    ///
    /// The configured base URL is used **exactly as given** first. Only if that
    /// route is absent is the alternate root tried once (bare gains `/v1`,
    /// versioned loses it).
    pub async fn complete(&self, request: CompletionRequest) -> Result<Completion> {
        // Gateways cut a silent connection after some minutes, and a long reasoning
        // turn is one. A server that answers with plain JSON instead is read as well.
        let stream = self.config.api == LlmApi::OpenAiResponses;
        self.run(request, stream, None::<fn(StreamEvent)>).await
    }

    /// Streams a completion's text, tool arguments, and usage via server-sent events.
    pub async fn stream(
        &self,
        request: CompletionRequest,
        emit: impl FnMut(StreamEvent),
    ) -> Result<Completion> {
        self.run(request, true, Some(emit)).await
    }

    async fn run<E: FnMut(StreamEvent)>(
        &self,
        request: CompletionRequest,
        stream: bool,
        mut emit: Option<E>,
    ) -> Result<Completion> {
        let deadline = request.deadline;
        let sent = Sent::from(&request);
        let mut body = completion::build_request(&self.config, request)?;
        responses::leave_out(&mut body, &self.unreadable.lock().unwrap());
        if stream {
            body["stream"] = json!(true);
            if self.config.api == LlmApi::OpenAiChat {
                body["stream_options"] = json!({"include_usage": true});
            }
        }
        let first_url = self.config.endpoint_url();
        let mut url = first_url.clone();
        let mut alternate = self.config.fallback_url();
        let mut budget = Budget::default();
        loop {
            let failure = match self.attempt(&url, &body, sent, deadline, &mut emit).await {
                Ok(completion) => return Ok(completion),
                Err(failure) => failure,
            };
            let (error, headers) = match failure {
                Failure::Failed(error, headers) => (error, headers),
                Failure::NoRoute(what) => {
                    if let Some(other) = alternate.take() {
                        url = other;
                        continue;
                    }
                    return Err(self.report(LlmError::new(
                        LlmErrorKind::Other,
                        format!(
                            "no {} route at either {} or {}: check BROWSER_USE_LLM_BASE_URL and BROWSER_USE_LLM_API ({what})",
                            self.config.api.label(),
                            path_of(&first_url),
                            path_of(&url),
                        ),
                    )));
                }
            };
            let unreadable = responses::unreadable(&body, &error);
            if !unreadable.is_empty() {
                tracing::warn!(?unreadable, "the provider could not read back its reasoning; sending the request without it");
                let mut known = self.unreadable.lock().unwrap();
                known.extend(unreadable);
                responses::leave_out(&mut body, &known);
                continue;
            }
            let delay = budget
                .after_failure(error.retry, &headers, SystemTime::now(), jitter())
                .filter(|delay| {
                    let resumed = Instant::now() + *delay + Duration::from_secs(1);
                    deadline.is_none_or(|deadline| resumed < deadline)
                });
            let Some(delay) = delay else {
                return Err(self.report(error));
            };
            tracing::warn!(
                kind = ?error.kind,
                status = error.status,
                "model request failed after {}/{MAX_ATTEMPTS} attempts, retrying in {:.1} s",
                budget.attempts,
                delay.as_secs_f64(),
            );
            // Also the way out for a gateway whose streaming is broken.
            if error.kind == LlmErrorKind::Transport
                && error.retry == Retry::Once
                && emit.is_none()
                && stream
            {
                body["stream"] = json!(false);
            }
            tokio::time::sleep(delay).await;
        }
    }

    /// Sends the request once.
    async fn attempt<E: FnMut(StreamEvent)>(
        &self,
        url: &str,
        body: &Value,
        sent: Sent,
        deadline: Option<Instant>,
        emit: &mut Option<E>,
    ) -> Result<Completion, Failure> {
        let clock = Clock::start(deadline);
        let end = clock.end_after(self.answer_timeout);
        let sending = self.authenticate(self.http.post(url)).json(body).send();
        let mut response = clock.until(end, sending).await?.map_err(|error| {
            // Unless it streams, the head comes once the answer is complete, so a broken
            // connection may have carried one that is billed.
            let unanswered = body["stream"] == true || error.is_connect();
            let retry = if unanswered {
                Retry::Transient
            } else {
                Retry::Once
            };
            broken(error, retry)
        })?;
        let status = response.status();
        let headers = response.headers().clone();
        let content_type = headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if status.is_success() && content_type.contains("text/html") {
            return Err(Failure::NoRoute("an HTML page instead of JSON".to_owned()));
        }

        let streamed = content_type.contains("text/event-stream")
            || body["stream"] == true && !content_type.contains("json");
        if status.is_success() && streamed {
            let mut emitted = false;
            let read = self
                .read_stream(&mut response, sent, &clock, &mut |event| {
                    if let Some(emit) = emit {
                        emitted = true;
                        emit(event);
                    }
                })
                .await;
            return read.map_err(|error| match emitted {
                // What the caller has seen cannot be taken back.
                true => error.retrying(Retry::Never).into(),
                false => Failure::Failed(error, headers),
            });
        }

        let text = match clock.until(end, response.text()).await? {
            Ok(text) => text,
            Err(error) if status.is_success() => return Err(broken(error, Retry::Once).into()),
            Err(_) => String::new(),
        };
        if status.is_success() {
            return completion::parse_completion(self.config.api, &text, sent)
                .map_err(|error| Failure::Failed(error.into(), headers));
        }
        Err(self.rejection(status, headers, &text, sent))
    }

    async fn read_stream(
        &self,
        response: &mut reqwest::Response,
        sent: Sent,
        clock: &Clock,
        emit: &mut impl FnMut(StreamEvent),
    ) -> Result<Completion, LlmError> {
        let mut decoder = SseDecoder::default();
        let mut state = StreamState::new(self.config.api, sent);
        let mut end = clock.end_after(self.answer_timeout);
        while let Some(chunk) = clock
            .until(end, response.chunk())
            .await?
            .map_err(|error| broken(error, Retry::Once))?
        {
            for event in decoder.push(&chunk)? {
                end = clock.end_after(self.stream_timeout);
                state
                    .event(&event, emit)
                    .map_err(|error| LlmError::from(error).costing(state.usage.clone()))?;
                if state.is_done() {
                    let usage = state.usage.clone();
                    return state
                        .finish()
                        .map_err(|error| LlmError::from(error).costing(usage));
                }
            }
        }
        Err(LlmError::new(
            LlmErrorKind::Transport,
            "the response stream ended before the response did",
        )
        .retrying(Retry::Once))
    }

    /// Words an HTTP error so that the operator sees what to change.
    fn rejection(&self, status: StatusCode, headers: HeaderMap, text: &str, sent: Sent) -> Failure {
        let body: Value = serde_json::from_str(text).unwrap_or_else(|_| json!(text));
        let error = LlmError::reported(Some(status.as_u16()), &body, sent);
        let said = provider_message(&body);
        // Anthropic names the model in a 404 without a code of its own, and a wrong
        // route may answer with the same error type.
        let unknown_model = error.code.as_deref() == Some("model_not_found")
            || status == StatusCode::NOT_FOUND && said.contains(&self.config.model);
        // OpenRouter also answers 404 when no provider takes the images or tools sent.
        if status == StatusCode::NOT_FOUND && !unknown_model && error.kind == LlmErrorKind::Other {
            return Failure::NoRoute(format!("HTTP {status}: {said}"));
        }
        let endpoint = self.config.api.label();
        // Cut after it is scrubbed: half a key would no longer be recognised.
        let said: String = self.scrub(&said).chars().take(300).collect();
        let message = if unknown_model {
            format!(
                "{:?} is not a model this {endpoint} endpoint offers (HTTP {status}: {said}); check BROWSER_USE_LLM_MODEL",
                self.config.model
            )
        } else if let Some(hint) = status_hint(&self.config.base_url, status.as_u16()) {
            format!("{hint} (HTTP {status}: {said})")
        } else if error.kind == LlmErrorKind::Auth && status != StatusCode::FORBIDDEN {
            format!("the {endpoint} endpoint rejected the API key (HTTP {status}: {said}); check BROWSER_USE_LLM_API_KEY")
        } else {
            format!("LLM request failed with HTTP {status}: {text}")
        };
        Failure::Failed(LlmError { message, ..error }, headers)
    }

    /// The error as callers get it.
    fn report(&self, error: LlmError) -> anyhow::Error {
        let message = self.scrub(&error.message);
        LlmError { message, ..error }.into()
    }

    /// `text` without the key and the gateway's host. Providers quote the one, error pages the other.
    fn scrub(&self, text: &str) -> String {
        let url = reqwest::Url::parse(&self.config.base_url).ok();
        let text = match url.as_ref().and_then(|url| url.host_str()) {
            Some(host) => text.replace(host, "<gateway>"),
            None => text.to_owned(),
        };
        scrub(&text, &self.config.api_key)
    }

    /// Applies the protocol's authentication. Anthropic uses `x-api-key` plus a
    /// required dated version header; the OpenAI formats use bearer auth.
    fn authenticate(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.config.api {
            LlmApi::AnthropicMessages => request
                .header("x-api-key", &self.config.api_key)
                .header("anthropic-version", ANTHROPIC_VERSION),
            _ => request.bearer_auth(&self.config.api_key),
        }
    }
}

/// A connection that failed, with its root cause and without the endpoint's URL.
fn broken(error: reqwest::Error, retry: Retry) -> LlmError {
    let retry = if error.is_builder() {
        Retry::Never
    } else {
        retry
    };
    let cause = anyhow::Error::new(error.without_url());
    LlmError::new(
        LlmErrorKind::Transport,
        format!("LLM request failed: {cause:#}"),
    )
    .retrying(retry)
}

fn path_of(url: &str) -> String {
    reqwest::Url::parse(url).map_or_else(|_| url.to_owned(), |url| url.path().to_owned())
}

/// Actionable guidance for a failing status, keyed off the endpoint host.
///
/// Browser Use's cloud LLM answers 401 for a bad key and 402 when credits run
/// out; both are operator-fixable and neither is obvious from the status alone.
/// Other hosts keep the plain error, because 402 elsewhere means something else.
fn status_hint(base_url: &str, status: u16) -> Option<&'static str> {
    if !base_url.contains("browser-use.com") {
        return None;
    }
    match status {
        401 => Some(
            "BROWSER_USE_LLM_API_KEY is invalid or missing. Get a new key at https://cloud.browser-use.com/new-api-key",
        ),
        402 => Some(
            "Browser Use credits exhausted. Add more at https://cloud.browser-use.com/billing",
        ),
        _ => None,
    }
}

impl LlmApi {
    /// Human-readable protocol name, used in route-failure messages.
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAiResponses => "OpenAI responses",
            Self::OpenAiChat => "OpenAI chat-completions",
            Self::AnthropicMessages => "Anthropic messages",
            #[cfg(feature = "bedrock")]
            Self::Bedrock => "Bedrock",
        }
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
