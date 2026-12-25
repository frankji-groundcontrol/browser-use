//! OpenAI **Chat Completions** (`POST {base}/chat/completions`), which most
//! OpenAI-compatible servers implement.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::completion::{
    mark_cached, openai_usage, tool_call, Completion, CompletionRequest, ConversationMessage,
    TokenUsage, ToolChoice,
};
use crate::config::LlmConfig;
use crate::error::LlmError;
use crate::message::{ContentPart, MessageContent};

/// Reasoning as compatible servers return it. DeepSeek and others refuse a
/// tool-calling turn that comes back without it.
const REASONING_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_details"];

pub(crate) fn build(config: &LlmConfig, request: CompletionRequest) -> Value {
    let cached = !request.tools.is_empty() && is_openrouter_claude(config);
    let mut messages = Vec::new();
    // A tool message holds text only, so its images follow the group of results.
    let mut images = Vec::new();
    for message in request.messages {
        if !matches!(message, ConversationMessage::Tool { .. }) {
            messages.extend(image_message(&mut images));
        }
        messages.push(match message {
            ConversationMessage::Chat(chat) => json!(chat),
            ConversationMessage::Assistant {
                text,
                tool_calls,
                replay,
            } => {
                let content = (!text.is_empty() || tool_calls.is_empty()).then_some(text);
                let mut turn = json!({"role": "assistant", "content": content});
                for (field, value) in replay.iter().filter_map(Value::as_object).flatten() {
                    turn[field] = value.clone();
                }
                if !tool_calls.is_empty() && turn["tool_calls"].is_null() {
                    turn["tool_calls"] = tool_calls
                        .into_iter()
                        .map(|call| json!({"type": "function", "id": call.id, "function": {"name": call.name, "arguments": call.arguments.to_string()}}))
                        .collect();
                }
                turn
            }
            ConversationMessage::Tool { call_id, content } => {
                let text = content.as_text();
                if let MessageContent::Parts(parts) = content {
                    images.extend(
                        parts
                            .into_iter()
                            .filter(|part| matches!(part, ContentPart::ImageUrl { .. })),
                    );
                }
                json!({"role": "tool", "tool_call_id": call_id, "content": text})
            }
        });
    }
    messages.extend(image_message(&mut images));
    let mut tools: Vec<Value> = request
        .tools
        .into_iter()
        .map(|tool| json!({"type": "function", "function": {"name": tool.name, "description": tool.description, "parameters": tool.parameters}}))
        .collect();
    if cached {
        mark_cached(tools.last_mut());
        mark_message(
            messages
                .iter_mut()
                .rfind(|message| message["role"] == "system"),
        );
        mark_message(messages.last_mut());
    }

    let mut body = json!({"model": config.model, "messages": messages});
    if let Some(max_tokens) = config.max_tokens {
        body["max_completion_tokens"] = json!(max_tokens);
    }
    if let Some(temperature) = config.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(effort) = &config.reasoning_effort {
        body["reasoning_effort"] = json!(effort);
    }
    if !tools.is_empty() {
        body["tools"] = json!(tools);
        if request.tool_choice == ToolChoice::Required {
            body["tool_choice"] = json!("required");
        }
    }
    body
}

fn image_message(images: &mut Vec<ContentPart>) -> Option<Value> {
    if images.is_empty() {
        return None;
    }
    let mut parts = vec![ContentPart::Text {
        text: "Images returned by the tool calls above:".to_owned(),
    }];
    parts.append(images);
    Some(json!({"role": "user", "content": parts}))
}

/// OpenRouter forwards cache marks to Claude; other servers may reject them.
fn is_openrouter_claude(config: &LlmConfig) -> bool {
    config.model.to_ascii_lowercase().contains("claude")
        && reqwest::Url::parse(&config.base_url)
            .is_ok_and(|url| url.host_str() == Some("openrouter.ai"))
}

fn mark_message(message: Option<&mut Value>) {
    let Some(message) = message else { return };
    if let Some(text) = message["content"].as_str() {
        message["content"] = json!([{"type": "text", "text": text}]);
    }
    mark_cached(
        message["content"]
            .as_array_mut()
            .and_then(|parts| parts.last_mut()),
    );
}

pub(crate) fn parse(body: &Value) -> Result<Completion> {
    let choice = &body["choices"][0];
    if choice.is_null() {
        return Err(anyhow!("LLM chat response contained no choices"));
    }
    let finish_reason = choice["finish_reason"].as_str();
    if let Some(reason @ ("length" | "content_filter")) = finish_reason {
        return Err(LlmError::incomplete(reason).into());
    }
    let message = &choice["message"];
    let mut replay: serde_json::Map<String, Value> = REASONING_FIELDS
        .into_iter()
        .filter(|field| !message[*field].is_null())
        .map(|field| (field.to_owned(), message[field].clone()))
        .collect();
    let calls = message["tool_calls"].as_array().into_iter().flatten();
    // Gemini signs its calls in there and refuses one that comes back without it.
    if calls.clone().any(|call| !call["extra_content"].is_null()) {
        replay.insert("tool_calls".to_owned(), message["tool_calls"].clone());
    }
    Ok(Completion {
        // Reasoning models, refusals and tool calls send a null content.
        text: message["content"].as_str().unwrap_or_default().to_owned(),
        tool_calls: calls
            .map(|call| {
                tool_call(
                    call["id"].as_str().unwrap_or_default(),
                    call["function"]["name"].as_str().unwrap_or_default(),
                    &call["function"]["arguments"],
                )
            })
            .collect::<Result<_, _>>()?,
        usage: usage(&body["usage"]),
        finish_reason: finish_reason.map(str::to_owned),
        replay: (!replay.is_empty())
            .then_some(Value::Object(replay))
            .into_iter()
            .collect(),
    })
}

pub(crate) fn usage(usage: &Value) -> Option<TokenUsage> {
    openai_usage(usage, "prompt_tokens", "completion_tokens")
}
