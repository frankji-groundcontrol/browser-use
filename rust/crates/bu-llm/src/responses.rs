//! OpenAI **Responses** API (`POST {base}/responses`), the default format.
//!
//! Shapes differ from Chat Completions in three ways that matter here:
//! - parts are typed `input_text` / `input_image`, and `output_text` in an
//!   assistant's turn
//! - the answer is an `output` ARRAY, and reasoning models put a `reasoning`
//!   item ahead of the `message` item, so the text cannot be read positionally
//! - truncation shows up as `status: "incomplete"` with
//!   `incomplete_details.reason`, not as `finish_reason`
//!
//! Requests are stateless: nothing is stored at the provider, and reasoning comes
//! back encrypted for the next request to carry.

use std::collections::HashSet;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::completion::{
    openai_usage, tool_call, Completion, CompletionRequest, ConversationMessage, TokenUsage,
    ToolChoice,
};
use crate::config::LlmConfig;
use crate::error::LlmError;
use crate::message::{ContentPart, MessageContent};

const ENCRYPTED_REASONING: &str = "reasoning.encrypted_content";

pub(crate) fn build(config: &LlmConfig, request: CompletionRequest) -> Value {
    let input: Vec<Value> = request.messages.into_iter().flat_map(items).collect();
    let tools: Vec<Value> = request
        .tools
        .into_iter()
        // Left out, `strict` means true, which makes optional parameters required.
        .map(|tool| json!({"type": "function", "name": tool.name, "description": tool.description, "parameters": tool.parameters, "strict": false}))
        .collect();
    let mut body = json!({"model": config.model, "input": input, "store": false});
    if let Some(max_tokens) = config.max_tokens {
        body["max_output_tokens"] = json!(max_tokens);
    }
    if let Some(temperature) = config.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(effort) = &config.reasoning_effort {
        body["reasoning"] = json!({"effort": effort});
    }
    if !tools.is_empty() {
        body["tools"] = json!(tools);
        body["include"] = json!([ENCRYPTED_REASONING]);
        if request.tool_choice == ToolChoice::Required {
            body["tool_choice"] = json!("required");
        }
    }
    body
}

fn items(message: ConversationMessage) -> Vec<Value> {
    match message {
        ConversationMessage::Chat(chat) => {
            let text_type = if chat.role == "assistant" {
                "output_text"
            } else {
                "input_text"
            };
            vec![json!({"role": chat.role, "content": parts(chat.content, text_type)})]
        }
        ConversationMessage::Assistant { replay, .. } if !replay.is_empty() => replay,
        ConversationMessage::Assistant {
            text, tool_calls, ..
        } => {
            let text = (!text.is_empty()).then(
                || json!({"role": "assistant", "content": [{"type": "output_text", "text": text}]}),
            );
            let calls = tool_calls.into_iter().map(|call| {
                json!({"type": "function_call", "call_id": call.id, "name": call.name, "arguments": call.arguments.to_string()})
            });
            text.into_iter().chain(calls).collect()
        }
        ConversationMessage::Tool { call_id, content } => {
            let output = match content {
                MessageContent::Text(text) => json!(text),
                content => parts(content, "input_text"),
            };
            vec![json!({"type": "function_call_output", "call_id": call_id, "output": output})]
        }
    }
}

fn parts(content: MessageContent, text_type: &str) -> Value {
    match content {
        MessageContent::Text(text) => json!([{"type": text_type, "text": text}]),
        MessageContent::Parts(parts) => parts
            .into_iter()
            .map(|part| match part {
                ContentPart::Text { text } => json!({"type": text_type, "text": text}),
                ContentPart::ImageUrl { image_url } => {
                    json!({"type": "input_image", "image_url": image_url.url})
                }
            })
            .collect(),
    }
}

pub(crate) fn parse(body: &Value) -> Result<Completion> {
    if body["status"] == "incomplete" {
        let reason = body["incomplete_details"]["reason"].as_str();
        return Err(LlmError::incomplete(reason.unwrap_or("unknown")).into());
    }
    let output = body["output"]
        .as_array()
        .ok_or_else(|| anyhow!("LLM response has no output"))?;
    let mut completion = Completion {
        usage: usage(&body["usage"]),
        finish_reason: body["status"].as_str().map(str::to_owned),
        replay: output.iter().filter_map(replayed).collect(),
        ..Default::default()
    };
    for item in output {
        match item["type"].as_str() {
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    if part["type"] == "output_text" {
                        completion
                            .text
                            .push_str(part["text"].as_str().unwrap_or_default());
                    }
                }
            }
            Some("function_call") => completion.tool_calls.push(tool_call(
                item["call_id"]
                    .as_str()
                    .or(item["id"].as_str())
                    .unwrap_or_default(),
                item["name"].as_str().unwrap_or_default(),
                &item["arguments"],
            )?),
            _ => {}
        }
    }
    Ok(completion)
}

/// An output item as the next request sends it back.
fn replayed(item: &Value) -> Option<Value> {
    match item["type"].as_str()? {
        // Without its sealed content the provider would look it up in what we asked
        // it not to store.
        "reasoning" => item["encrypted_content"]
            .as_str()
            .filter(|sealed| !sealed.is_empty())
            .map(|_| item.clone()),
        "message" | "function_call" => {
            let mut item = item.clone();
            // An item with an id is refused once its reasoning item is left out.
            item.as_object_mut()?.remove("id");
            Some(item)
        }
        _ => None,
    }
}

/// Which parts of `body` a rejection says the provider cannot read: the ids of
/// reasoning items, or [`ENCRYPTED_REASONING`] where the model has none to give.
pub(crate) fn unreadable(body: &Value, error: &LlmError) -> Vec<String> {
    if error.code.as_deref() != Some("invalid_encrypted_content") {
        // OpenAI's models without reasoning refuse the `include` itself.
        let unsupported = body.get("include").is_some()
            && error
                .message
                .to_lowercase()
                .contains("encrypted content is not supported");
        return unsupported
            .then(|| ENCRYPTED_REASONING.to_owned())
            .into_iter()
            .collect();
    }
    let sent = body["input"].as_array().into_iter().flatten();
    let ids: Vec<String> = sent
        .filter(|item| item["type"] == "reasoning")
        .map(|item| item["id"].as_str().unwrap_or_default().to_owned())
        .collect();
    let named: Vec<String> = ids
        .iter()
        .filter(|id| !id.is_empty() && error.message.contains(id.as_str()))
        .cloned()
        .collect();
    if named.is_empty() {
        ids
    } else {
        named
    }
}

/// Takes out what [`unreadable`] found, in this request or an earlier one. The
/// model loses that reasoning, not the run.
pub(crate) fn leave_out(body: &mut Value, unreadable: &HashSet<String>) {
    let Some(body) = body.as_object_mut() else {
        return;
    };
    if unreadable.contains(ENCRYPTED_REASONING) {
        body.remove("include");
    }
    if let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) {
        input.retain(|item| {
            item["type"] != "reasoning"
                || !unreadable.contains(item["id"].as_str().unwrap_or_default())
        });
    }
}

pub(crate) fn usage(usage: &Value) -> Option<TokenUsage> {
    openai_usage(usage, "input_tokens", "output_tokens")
}
