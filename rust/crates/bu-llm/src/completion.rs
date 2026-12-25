//! The provider-neutral request and reply, and what every wire format shares.

use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{LlmApi, LlmConfig};
use crate::error::{LlmError, LlmErrorKind, Sent};
use crate::message::{ChatMessage, MessageContent};
use crate::{anthropic, openai, responses};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Completion {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<TokenUsage>,
    pub finish_reason: Option<String>,
    /// Provider data (reasoning, thinking signatures) that the next request has to
    /// carry back unchanged. `ConversationMessage::from(completion)` keeps it.
    #[serde(default)]
    pub replay: Vec<Value>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct TokenUsage {
    /// All input, the cached part included.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum ToolChoice {
    #[default]
    Auto,
    /// The model must call one of the tools. A model that refuses this fails with
    /// [`LlmErrorKind::ToolChoiceRejected`].
    Required,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ConversationMessage {
    Chat(ChatMessage),
    Assistant {
        text: String,
        tool_calls: Vec<ToolCall>,
        /// [`Completion::replay`] of the reply this was; empty for one we wrote.
        #[serde(default)]
        replay: Vec<Value>,
    },
    Tool {
        call_id: String,
        /// Text, or text and images.
        content: MessageContent,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CompletionRequest {
    pub messages: Vec<ConversationMessage>,
    pub tools: Vec<ToolDefinition>,
    #[serde(default)]
    pub tool_choice: ToolChoice,
    /// The call returns by this time, answered or not, and does not start a wait
    /// that would reach it.
    #[serde(skip)]
    pub deadline: Option<Instant>,
}
impl From<Completion> for ConversationMessage {
    fn from(completion: Completion) -> Self {
        Self::Assistant {
            text: completion.text,
            tool_calls: completion.tool_calls,
            replay: completion.replay,
        }
    }
}
impl ConversationMessage {
    /// Takes Claude's thinking out of a turn. Its signature covers the system prompt,
    /// the tools and every message before it, and Claude refuses it once any of those
    /// changed, so this goes with every rewrite of an earlier message. After a rewrite
    /// all later thinking has to go: a gap within it is refused too.
    /// <https://platform.claude.com/docs/en/build-with-claude/preserved-thinking/prefix-checks>
    pub fn drop_signed_thinking(&mut self) {
        if let Self::Assistant { replay, .. } = self {
            replay.retain(|block| {
                !matches!(
                    block["type"].as_str(),
                    Some("thinking" | "redacted_thinking")
                )
            });
        }
    }
}
impl From<Vec<ChatMessage>> for CompletionRequest {
    fn from(messages: Vec<ChatMessage>) -> Self {
        Self {
            messages: messages
                .into_iter()
                .map(ConversationMessage::Chat)
                .collect(),
            ..Default::default()
        }
    }
}

fn validate_tool(name: &str, parameters: &Value) -> Result<()> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(anyhow!("invalid tool name: {name:?}"));
    }
    if !parameters.is_object() {
        return Err(anyhow!("tool parameters must be a JSON object"));
    }
    Ok(())
}
pub(crate) fn validate(req: &CompletionRequest) -> Result<()> {
    for t in &req.tools {
        validate_tool(&t.name, &t.parameters)?;
    }
    for m in &req.messages {
        if let ConversationMessage::Assistant { tool_calls, .. } = m {
            for c in tool_calls {
                if c.id.is_empty() || c.name.is_empty() || !c.arguments.is_object() {
                    return Err(anyhow!("invalid tool call"));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn build_request(config: &LlmConfig, request: CompletionRequest) -> Result<Value> {
    validate(&request)?;
    match config.api {
        LlmApi::OpenAiChat => Ok(openai::build(config, request)),
        LlmApi::OpenAiResponses => Ok(responses::build(config, request)),
        LlmApi::AnthropicMessages => Ok(anthropic::build(config, request)),
        #[cfg(feature = "bedrock")]
        LlmApi::Bedrock => Err(anyhow!(
            "bedrock is not driven over HTTP; use BedrockChatClient"
        )),
    }
}

pub(crate) fn parse_completion(api: LlmApi, body: &str, sent: Sent) -> Result<Completion> {
    let value: Value = serde_json::from_str(body).context("failed to parse LLM response")?;
    if let Some(error) = LlmError::inside_200(&value, sent) {
        return Err(error.into());
    }
    parse_value(api, &value).map_err(|error| {
        let usage = match api {
            LlmApi::OpenAiChat => openai::usage(&value["usage"]),
            LlmApi::OpenAiResponses => responses::usage(&value["usage"]),
            LlmApi::AnthropicMessages => anthropic::usage(&value["usage"]),
            #[cfg(feature = "bedrock")]
            LlmApi::Bedrock => None,
        };
        LlmError::from(error).costing(usage).into()
    })
}

/// Reads a reply that is known not to be a failure.
pub(crate) fn parse_value(api: LlmApi, value: &Value) -> Result<Completion> {
    match api {
        LlmApi::OpenAiChat => openai::parse(value),
        LlmApi::OpenAiResponses => responses::parse(value),
        LlmApi::AnthropicMessages => anthropic::parse(value),
        #[cfg(feature = "bedrock")]
        LlmApi::Bedrock => Err(anyhow!("bedrock completion parser unavailable")),
    }
}

/// A tool call as the model made it. `arguments` is an object, or its JSON text.
pub(crate) fn tool_call(id: &str, name: &str, arguments: &Value) -> Result<ToolCall, LlmError> {
    let unusable = |why: String| LlmError::new(LlmErrorKind::InvalidReply, why);
    if id.is_empty() || name.is_empty() {
        return Err(unusable(
            "the reply has a tool call without an id or name".into(),
        ));
    }
    let arguments = match arguments.as_str() {
        // A tool without parameters may be called with no text at all.
        Some(text) if text.trim().is_empty() => Value::Object(Default::default()),
        Some(text) => serde_json::from_str(text).map_err(|error| {
            unusable(format!(
                "the arguments of tool call {name} are not JSON: {error}"
            ))
        })?,
        None => arguments.clone(),
    };
    if !arguments.is_object() {
        return Err(unusable(format!(
            "the arguments of tool call {name} are not a JSON object"
        )));
    }
    Ok(ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
    })
}

/// Token usage in OpenAI's form, where the input count includes the cached part.
pub(crate) fn openai_usage(usage: &Value, input: &str, output: &str) -> Option<TokenUsage> {
    let details = &usage[format!("{input}_details")];
    let input_tokens = usage[input].as_u64()?;
    let output_tokens = usage[output].as_u64()?;
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        total_tokens: usage["total_tokens"]
            .as_u64()
            .unwrap_or(input_tokens.saturating_add(output_tokens)),
        cache_read_tokens: details["cached_tokens"].as_u64().unwrap_or(0),
        cache_write_tokens: details["cache_write_tokens"].as_u64().unwrap_or(0),
    })
}

/// Marks a content block or tool as the end of a cached prefix. Claude caches
/// nothing unless asked, so without it every turn re-bills the whole prompt.
pub(crate) fn mark_cached(block: Option<&mut Value>) {
    if let Some(block) = block {
        block["cache_control"] = serde_json::json!({"type": "ephemeral"});
    }
}
