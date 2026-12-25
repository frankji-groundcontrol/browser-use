use std::collections::BTreeMap;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::completion::{parse_value, tool_call, Completion, TokenUsage};
use crate::config::LlmApi;
use crate::error::{LlmError, Sent};
use crate::{anthropic, openai, responses};

/// A provider-neutral piece of a streamed completion.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments: String,
    },
    Usage(TokenUsage),
}

#[derive(Default)]
pub(crate) struct SseDecoder {
    line: Vec<u8>,
    data: Vec<String>,
    event_bytes: usize,
}

impl SseDecoder {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for &byte in bytes {
            self.event_bytes += 1;
            if self.event_bytes > 8 * 1024 * 1024 {
                return Err(anyhow!("LLM stream event exceeded 8 MiB"));
            }
            if byte == b'\n' {
                let line = std::mem::take(&mut self.line);
                let line = String::from_utf8(line).context("LLM stream contained invalid UTF-8")?;
                let line = line.strip_suffix('\r').unwrap_or(&line);
                if line.is_empty() {
                    self.event_bytes = 0;
                    if !self.data.is_empty() {
                        out.push(self.data.join("\n"));
                        self.data.clear();
                    }
                } else if let Some(value) = line.strip_prefix("data:") {
                    self.data
                        .push(value.strip_prefix(' ').unwrap_or(value).to_owned());
                }
            } else {
                self.line.push(byte);
                if self.line.len() > 8 * 1024 * 1024 {
                    return Err(anyhow!("LLM stream event exceeded 8 MiB"));
                }
            }
        }
        Ok(out)
    }
}

#[derive(Default)]
struct PartialTool {
    id: String,
    name: String,
    arguments: String,
}

pub(crate) struct StreamState {
    api: LlmApi,
    sent: Sent,
    text: String,
    tools: BTreeMap<usize, PartialTool>,
    /// The reply in the provider's own form, for [`Completion::replay`].
    items: BTreeMap<usize, Value>,
    usage: Option<TokenUsage>,
    finish_reason: Option<String>,
    done: bool,
}

impl StreamState {
    pub(crate) fn new(api: LlmApi, sent: Sent) -> Self {
        Self {
            api,
            sent,
            text: String::new(),
            tools: BTreeMap::new(),
            items: BTreeMap::new(),
            usage: None,
            finish_reason: None,
            done: false,
        }
    }
    pub(crate) fn is_done(&self) -> bool {
        self.done
    }

    pub(crate) fn event(&mut self, data: &str, emit: &mut impl FnMut(StreamEvent)) -> Result<()> {
        if data == "[DONE]" {
            // The other formats end with an event of their own.
            self.done |= self.api == LlmApi::OpenAiChat;
            return Ok(());
        }
        let value: Value =
            serde_json::from_str(data).context("failed to parse LLM stream event")?;
        if let Some(error) = LlmError::inside_200(&value, self.sent) {
            return Err(error.into());
        }
        match self.api {
            LlmApi::OpenAiChat => self.chat_event(&value, emit),
            LlmApi::OpenAiResponses => self.responses_event(&value, emit),
            LlmApi::AnthropicMessages => self.anthropic_event(&value, emit),
            #[cfg(feature = "bedrock")]
            LlmApi::Bedrock => Err(anyhow!("Bedrock HTTP streaming is unsupported")),
        }
    }

    fn chat_event(&mut self, value: &Value, emit: &mut impl FnMut(StreamEvent)) -> Result<()> {
        if let Some(usage) = openai::usage(&value["usage"]) {
            self.usage = Some(usage.clone());
            emit(StreamEvent::Usage(usage));
        }
        let Some(choice) = value["choices"].as_array().and_then(|items| items.first()) else {
            return Ok(());
        };
        if let Some(reason) = choice["finish_reason"].as_str() {
            if reason == "length" || reason == "content_filter" {
                return Err(LlmError::incomplete(reason).into());
            }
            self.finish_reason = Some(reason.to_owned());
        }
        if let Some(text) = choice["delta"]["content"].as_str() {
            self.text.push_str(text);
            emit(StreamEvent::TextDelta(text.to_owned()));
        }
        for field in ["reasoning_content", "reasoning"] {
            if let Some(text) = choice["delta"][field].as_str() {
                self.items.entry(0).or_insert_with(|| json!({}));
                self.append(0, field, text);
            }
        }
        if let Some(calls) = choice["delta"]["tool_calls"].as_array() {
            for call in calls {
                let index = call["index"].as_u64().unwrap_or(self.tools.len() as u64) as usize;
                let tool = self.ensure_tool(index)?;
                if let Some(id) = call["id"].as_str() {
                    tool.id = id.to_owned();
                }
                if let Some(name) = call["function"]["name"].as_str() {
                    tool.name = name.to_owned();
                }
                let args = call["function"]["arguments"].as_str().unwrap_or_default();
                tool.arguments.push_str(args);
                emit(StreamEvent::ToolCallDelta {
                    index,
                    id: (!tool.id.is_empty()).then(|| tool.id.clone()),
                    name: (!tool.name.is_empty()).then(|| tool.name.clone()),
                    arguments: args.to_owned(),
                });
            }
        }
        Ok(())
    }

    fn responses_event(&mut self, value: &Value, emit: &mut impl FnMut(StreamEvent)) -> Result<()> {
        match value["type"].as_str().unwrap_or_default() {
            "response.output_text.delta" => {
                if let Some(text) = value["delta"].as_str() {
                    self.text.push_str(text);
                    emit(StreamEvent::TextDelta(text.to_owned()));
                }
            }
            "response.function_call_arguments.delta" => {
                let index = value["output_index"]
                    .as_u64()
                    .unwrap_or(self.tools.len() as u64) as usize;
                let args = value["delta"].as_str().unwrap_or_default();
                self.ensure_tool(index)?.arguments.push_str(args);
                emit(StreamEvent::ToolCallDelta {
                    index,
                    id: None,
                    name: None,
                    arguments: args.to_owned(),
                });
            }
            "response.output_item.added" => {
                if value["item"]["type"] == "function_call" {
                    let index = value["output_index"]
                        .as_u64()
                        .unwrap_or(self.tools.len() as u64)
                        as usize;
                    let tool = self.ensure_tool(index)?;
                    tool.id = value["item"]["call_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    tool.name = value["item"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                }
            }
            "response.output_item.done" => {
                let index = value["output_index"]
                    .as_u64()
                    .unwrap_or(self.items.len() as u64) as usize;
                self.output_item(index, &value["item"], emit)?;
            }
            "response.completed" => {
                self.done = true;
                let response = &value["response"];
                self.finish_reason = response["status"].as_str().map(ToOwned::to_owned);
                if let Some(usage) = responses::usage(&response["usage"]) {
                    self.usage = Some(usage.clone());
                    emit(StreamEvent::Usage(usage));
                }
                // Some gateways leave this empty and send the items only one by one.
                let output = response["output"].as_array().into_iter().flatten();
                for (index, item) in output.enumerate() {
                    if index == 0 {
                        self.items.clear();
                    }
                    self.output_item(index, item, emit)?;
                }
            }
            "response.incomplete" => {
                let reason = value["response"]["incomplete_details"]["reason"].as_str();
                return Err(LlmError::incomplete(reason.unwrap_or("unknown")).into());
            }
            _ => {}
        }
        Ok(())
    }

    /// Takes in a finished output item. A tool call in it is authoritative; what
    /// its deltas have not delivered yet is emitted now.
    fn output_item(
        &mut self,
        output_index: usize,
        item: &Value,
        emit: &mut impl FnMut(StreamEvent),
    ) -> Result<()> {
        self.items.insert(output_index, item.clone());
        if item["type"] != "function_call" {
            return Ok(());
        }
        let id = item["call_id"].as_str().unwrap_or_default().to_owned();
        let index = self
            .tools
            .iter()
            .find_map(|(index, tool)| (tool.id == id).then_some(*index))
            .unwrap_or(output_index);
        let tool = self.ensure_tool(index)?;
        tool.id = id;
        tool.name = item["name"].as_str().unwrap_or_default().to_owned();
        let arguments = item["arguments"].as_str().unwrap_or("{}");
        let remaining = arguments
            .strip_prefix(&tool.arguments)
            .unwrap_or_default()
            .to_owned();
        tool.arguments = arguments.to_owned();
        if !remaining.is_empty() {
            emit(StreamEvent::ToolCallDelta {
                index,
                id: Some(tool.id.clone()),
                name: Some(tool.name.clone()),
                arguments: remaining,
            });
        }
        Ok(())
    }

    /// Extends one string of the provider's reply as its deltas arrive.
    fn append(&mut self, index: usize, key: &str, piece: &str) {
        let Some(item) = self.items.get_mut(&index) else {
            return;
        };
        match &mut item[key] {
            Value::String(text) => text.push_str(piece),
            slot => *slot = json!(piece),
        }
    }

    fn anthropic_event(&mut self, value: &Value, emit: &mut impl FnMut(StreamEvent)) -> Result<()> {
        match value["type"].as_str().unwrap_or_default() {
            "message_start" => {
                if let Some(usage) = anthropic::usage(&value["message"]["usage"]) {
                    self.usage = Some(usage.clone());
                    emit(StreamEvent::Usage(usage));
                }
            }
            "content_block_start" => {
                let index = value["index"].as_u64().unwrap_or(self.items.len() as u64) as usize;
                self.items.insert(index, value["content_block"].clone());
                if value["content_block"]["type"] == "tool_use" {
                    let tool = self.ensure_tool(index)?;
                    tool.id = value["content_block"]["id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    tool.name = value["content_block"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                }
            }
            "content_block_delta" => {
                let index = value["index"].as_u64().unwrap_or(0) as usize;
                for key in ["text", "thinking", "signature"] {
                    if let Some(piece) = value["delta"][key].as_str() {
                        self.append(index, key, piece);
                    }
                }
                if value["delta"]["type"] == "text_delta" {
                    if let Some(text) = value["delta"]["text"].as_str() {
                        self.text.push_str(text);
                        emit(StreamEvent::TextDelta(text.to_owned()));
                    }
                } else if value["delta"]["type"] == "input_json_delta" {
                    let args = value["delta"]["partial_json"].as_str().unwrap_or_default();
                    self.ensure_tool(index)?.arguments.push_str(args);
                    emit(StreamEvent::ToolCallDelta {
                        index,
                        id: None,
                        name: None,
                        arguments: args.to_owned(),
                    });
                }
            }
            "message_delta" => {
                if let Some(reason) = value["delta"]["stop_reason"].as_str() {
                    self.finish_reason = Some(reason.to_owned());
                    if matches!(reason, "max_tokens" | "model_context_window_exceeded") {
                        return Err(LlmError::incomplete(reason).into());
                    }
                }
                if let Some(output_tokens) = value["usage"]["output_tokens"].as_u64() {
                    let previous = self.usage.clone().unwrap_or_default();
                    let usage = TokenUsage {
                        output_tokens,
                        total_tokens: previous.input_tokens + output_tokens,
                        ..previous
                    };
                    self.usage = Some(usage.clone());
                    emit(StreamEvent::Usage(usage));
                }
            }
            "message_stop" => self.done = true,
            _ => {}
        }
        Ok(())
    }

    fn ensure_tool(&mut self, index: usize) -> Result<&mut PartialTool> {
        if self.tools.len() >= 1024 && !self.tools.contains_key(&index) {
            return Err(anyhow!("LLM stream exceeded 1024 tool calls"));
        }
        Ok(self.tools.entry(index).or_default())
    }

    pub(crate) fn finish(mut self) -> Result<Completion> {
        if !self.done {
            return Err(anyhow!("LLM stream ended before a terminal event"));
        }
        let mut completion = Completion {
            text: self.text,
            usage: self.usage,
            finish_reason: self.finish_reason,
            ..Default::default()
        };
        if self.api == LlmApi::OpenAiResponses {
            // The finished items outrank the deltas they were built from.
            let items: Vec<Value> = std::mem::take(&mut self.items).into_values().collect();
            let whole = parse_value(self.api, &json!({"output": items}))?;
            completion.replay = whole.replay;
            if !whole.text.is_empty() {
                completion.text = whole.text;
            }
            if !whole.tool_calls.is_empty() {
                completion.tool_calls = whole.tool_calls;
                return Ok(completion);
            }
        }
        for (index, tool) in self.tools {
            let call = tool_call(&tool.id, &tool.name, &Value::String(tool.arguments))?;
            if self.api == LlmApi::AnthropicMessages {
                self.items.entry(index).and_modify(|block| {
                    block["input"] = call.arguments.clone();
                });
            }
            completion.tool_calls.push(call);
        }
        completion.replay.extend(self.items.into_values());
        Ok(completion)
    }
}
