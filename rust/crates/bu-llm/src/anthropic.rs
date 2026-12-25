//! Anthropic Messages API request/response bodies.
//!
//! Genuinely different from the OpenAI shapes, not a header swap:
//!
//! - `system` is a **top-level field**, not a message role, so system messages
//!   must be hoisted out of the array.
//! - `max_tokens` is **required**.
//! - Images are `{type:"image", source:{type:"base64", media_type, data}}`
//!   rather than an `image_url` carrying a data URL.
//! - Auth is `x-api-key` plus a required `anthropic-version` header.

use anyhow::Result;
use serde_json::{json, Value};

use crate::completion::{
    mark_cached, tool_call, Completion, CompletionRequest, ConversationMessage, TokenUsage,
    ToolChoice,
};
use crate::config::{LlmConfig, DEFAULT_MAX_TOKENS};
use crate::error::{LlmError, LlmErrorKind};
use crate::message::{ContentPart, MessageContent};

/// Anthropic's dated API version. Required on every request.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Builds a Messages request, hoisting system messages into the top-level
/// `system` field.
///
/// Several system messages are joined rather than dropped, and a non-system
/// message that follows one still keeps its order in `messages`. Consecutive
/// messages of one role become one, so the results of parallel tool calls arrive
/// together.
pub(crate) fn build(config: &LlmConfig, request: CompletionRequest) -> Value {
    let mut system = Vec::new();
    let mut messages: Vec<(&str, Vec<Value>)> = Vec::new();
    for message in request.messages {
        let (role, mut content) = match message {
            ConversationMessage::Chat(chat) if chat.role == "system" => {
                system.push(chat.content.as_text());
                continue;
            }
            // Anthropic accepts only "user" and "assistant".
            ConversationMessage::Chat(chat) if chat.role == "assistant" => {
                ("assistant", blocks(chat.content))
            }
            ConversationMessage::Chat(chat) => ("user", blocks(chat.content)),
            ConversationMessage::Assistant { replay, .. } if !replay.is_empty() => {
                ("assistant", replay)
            }
            ConversationMessage::Assistant {
                text, tool_calls, ..
            } => {
                let mut content = blocks(MessageContent::Text(text));
                content.extend(tool_calls.into_iter().map(|call| {
                    json!({"type": "tool_use", "id": call.id, "name": call.name, "input": call.arguments})
                }));
                ("assistant", content)
            }
            ConversationMessage::Tool { call_id, content } => {
                let result = json!({"type": "tool_result", "tool_use_id": call_id, "content": blocks(content)});
                ("user", vec![result])
            }
        };
        content.retain(|block| !is_empty_text(block));
        match messages.last_mut() {
            Some((last, earlier)) if *last == role => earlier.append(&mut content),
            _ if content.is_empty() => {}
            _ => messages.push((role, content)),
        }
    }
    let mut tools: Vec<Value> = request
        .tools
        .into_iter()
        .map(|tool| json!({"name": tool.name, "description": tool.description, "input_schema": tool.parameters}))
        .collect();
    let mut system = json!(system.join("\n\n"));
    // One-shot calls have no later turn to read the cache, and writing it costs extra.
    if !tools.is_empty() {
        mark_cached(tools.last_mut());
        if system != "" {
            system = json!([{"type": "text", "text": system}]);
            mark_cached(system.get_mut(0));
        }
        if let Some(("user", content)) = messages.last_mut() {
            mark_cached(content.last_mut());
        }
    }

    let messages: Vec<Value> = messages
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect();
    let mut body = json!({
        "model": config.model,
        "max_tokens": config.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
        "messages": messages,
    });
    if system != "" {
        body["system"] = system;
    }
    if let Some(temperature) = config.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(effort) = &config.reasoning_effort {
        body["thinking"] = json!({"type": "adaptive"});
        body["output_config"] = json!({"effort": effort});
    }
    if !tools.is_empty() {
        body["tools"] = json!(tools);
        // Claude refuses a forced tool while it thinks.
        if request.tool_choice == ToolChoice::Required && config.reasoning_effort.is_none() {
            body["tool_choice"] = json!({"type": "any"});
        }
    }
    body
}

/// Anthropic refuses a request that holds one, even in a turn it wrote itself.
fn is_empty_text(block: &Value) -> bool {
    block["type"] == "text" && block["text"] == ""
}

fn blocks(content: MessageContent) -> Vec<Value> {
    let mut blocks: Vec<Value> = match content {
        MessageContent::Text(text) => vec![json!({"type": "text", "text": text})],
        MessageContent::Parts(parts) => parts
            .into_iter()
            .map(|part| match part {
                ContentPart::Text { text } => json!({"type": "text", "text": text}),
                ContentPart::ImageUrl { image_url } => {
                    json!({"type": "image", "source": image_source(&image_url.url)})
                }
            })
            .collect(),
    };
    blocks.retain(|block| !is_empty_text(block));
    blocks
}

fn image_source(url: &str) -> Value {
    match split_data_url(url) {
        Some((media_type, data)) => {
            json!({"type": "base64", "media_type": media_type, "data": data})
        }
        None => json!({"type": "url", "url": url}),
    }
}

/// Splits `data:image/png;base64,AAAA` into its media type and payload.
fn split_data_url(url: &str) -> Option<(String, &str)> {
    let (scheme, rest) = url.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("data") {
        return None;
    }
    let (meta, data) = rest.split_once(',')?;
    let media_type = meta.strip_suffix(";base64")?;
    Some((media_type.to_ascii_lowercase(), data))
}

/// Reads a Messages response. Its content blocks go back unchanged in the next
/// request: thinking blocks are signed and tied to the tool calls after them.
pub(crate) fn parse(body: &Value) -> Result<Completion> {
    check_stop(body)?;
    let content = body["content"]
        .as_array()
        .filter(|content| !content.is_empty());
    let content = content.ok_or_else(|| {
        LlmError::new(
            LlmErrorKind::InvalidReply,
            "Anthropic response contained no content blocks",
        )
    })?;
    let mut completion = Completion {
        usage: usage(&body["usage"]),
        finish_reason: body["stop_reason"].as_str().map(str::to_owned),
        replay: content.clone(),
        ..Default::default()
    };
    for block in content {
        match block["type"].as_str() {
            Some("text") => completion
                .text
                .push_str(block["text"].as_str().unwrap_or_default()),
            Some("tool_use") => completion.tool_calls.push(tool_call(
                block["id"].as_str().unwrap_or_default(),
                block["name"].as_str().unwrap_or_default(),
                &block["input"],
            )?),
            _ => {}
        }
    }
    Ok(completion)
}

/// Refuses a reply that is not whole. `end` is the body, or the delta that ends a stream.
pub(crate) fn check_stop(end: &Value) -> Result<(), LlmError> {
    match end["stop_reason"].as_str() {
        Some(reason @ ("max_tokens" | "model_context_window_exceeded")) => {
            Err(LlmError::incomplete(reason))
        }
        // What came before it is not an answer either, says Anthropic.
        Some("refusal") => {
            let details = &end["stop_details"];
            let why = details["explanation"].as_str();
            let why = why
                .or(details["category"].as_str())
                .unwrap_or("no reason given");
            Err(LlmError::new(
                LlmErrorKind::Other,
                format!("the model declined the request (refusal): {why}"),
            ))
        }
        _ => Ok(()),
    }
}

/// Anthropic counts cached input apart from `input_tokens`.
pub(crate) fn usage(usage: &Value) -> Option<TokenUsage> {
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    let cache_read_tokens = count("cache_read_input_tokens");
    let cache_write_tokens = count("cache_creation_input_tokens");
    let input_tokens = usage["input_tokens"].as_u64()? + cache_read_tokens + cache_write_tokens;
    let output_tokens = count("output_tokens");
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        total_tokens: input_tokens + output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    })
}
