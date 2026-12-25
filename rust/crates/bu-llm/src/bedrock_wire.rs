//! Conversion at the AWS Converse boundary; no transport or credential handling.
use anyhow::{anyhow, Context, Result};
use aws_sdk_bedrockruntime::types::*;
use aws_smithy_types::{Document, Number};
use serde_json::Value;

use crate::{
    message::MessageContent, Completion, CompletionRequest, ConversationMessage, LlmError,
    TokenUsage, ToolCall, ToolChoice as Choice,
};

/// With `claude`, a request with tools marks its tools, system prompt and
/// conversation for caching, which Claude does only when asked.
pub(super) fn request(
    req: CompletionRequest,
    claude: bool,
) -> Result<(
    Vec<SystemContentBlock>,
    Vec<Message>,
    Option<ToolConfiguration>,
)> {
    crate::completion::validate(&req)?;
    let cache = |marked: bool| {
        let point = CachePointBlock::builder().r#type(CachePointType::Default);
        marked.then(|| point.build()).transpose()
    };
    let cached = claude && !req.tools.is_empty();
    let mut system = Vec::new();
    // Converse wants roles to alternate, so parallel results share one message.
    let mut messages: Vec<(ConversationRole, Vec<ContentBlock>)> = Vec::new();
    for message in req.messages {
        let (role, blocks) = match message {
            ConversationMessage::Chat(chat) if chat.role == "system" => {
                system.push(SystemContentBlock::Text(chat.content.as_text()));
                continue;
            }
            ConversationMessage::Chat(chat) => {
                let role = match chat.role.as_str() {
                    "user" => ConversationRole::User,
                    "assistant" => ConversationRole::Assistant,
                    _ => return Err(anyhow!("unsupported Bedrock conversation role")),
                };
                (role, super::content_blocks(&chat.content)?)
            }
            ConversationMessage::Assistant {
                text, tool_calls, ..
            } => {
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(ContentBlock::Text(text));
                }
                for call in tool_calls {
                    blocks.push(ContentBlock::ToolUse(
                        ToolUseBlock::builder()
                            .tool_use_id(call.id)
                            .name(call.name)
                            .input(to_document(call.arguments))
                            .build()?,
                    ));
                }
                (ConversationRole::Assistant, blocks)
            }
            ConversationMessage::Tool { call_id, content } => {
                if call_id.is_empty() {
                    return Err(anyhow!("tool result requires a call id"));
                }
                (
                    ConversationRole::User,
                    vec![ContentBlock::ToolResult(
                        ToolResultBlock::builder()
                            .tool_use_id(call_id)
                            .set_content(Some(result_blocks(&content)?))
                            .build()?,
                    )],
                )
            }
        };
        if blocks.is_empty() {
            // A reply that said nothing; Converse refuses it as a turn.
            continue;
        }
        match messages.last_mut() {
            Some((last, earlier)) if *last == role => earlier.extend(blocks),
            _ => messages.push((role, blocks)),
        }
    }
    if let Some((ConversationRole::User, blocks)) = messages.last_mut() {
        blocks.extend(cache(cached)?.map(ContentBlock::CachePoint));
    }
    let messages = messages
        .into_iter()
        .map(|(role, blocks)| {
            let message = Message::builder().role(role).set_content(Some(blocks));
            Ok(message.build()?)
        })
        .collect::<Result<_>>()?;
    let system_mark = cache(cached && !system.is_empty())?;
    system.extend(system_mark.map(SystemContentBlock::CachePoint));
    let tools = if req.tools.is_empty() {
        None
    } else {
        let mut builder = ToolConfiguration::builder();
        for tool in req.tools {
            builder = builder.tools(Tool::ToolSpec(
                ToolSpecification::builder()
                    .name(tool.name)
                    .description(tool.description)
                    .input_schema(ToolInputSchema::Json(to_document(tool.parameters)))
                    .build()?,
            ));
        }
        if let Some(point) = cache(cached)? {
            builder = builder.tools(Tool::CachePoint(point));
        }
        if req.tool_choice == Choice::Required {
            builder = builder.tool_choice(ToolChoice::Any(AnyToolChoice::builder().build()));
        }
        Some(builder.build()?)
    };
    Ok((system, messages, tools))
}

fn result_blocks(content: &MessageContent) -> Result<Vec<ToolResultContentBlock>> {
    let blocks = super::content_blocks(content)?;
    Ok(blocks
        .into_iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(ToolResultContentBlock::Text(text)),
            ContentBlock::Image(image) => Some(ToolResultContentBlock::Image(image)),
            _ => None,
        })
        .collect())
}

pub(super) fn completion(
    output: &ConverseOutput,
    stop: &StopReason,
    usage: Option<&aws_sdk_bedrockruntime::types::TokenUsage>,
) -> Result<Completion> {
    check_stop(stop)?;
    let message = output
        .as_message()
        .map_err(|_| anyhow!("Bedrock output was not a message"))?;
    let mut completion = Completion {
        finish_reason: Some(stop.as_str().into()),
        usage: usage.map(token_usage).transpose()?,
        ..Default::default()
    };
    for block in message.content() {
        match block {
            ContentBlock::Text(text) => completion.text.push_str(text),
            ContentBlock::ToolUse(tool) => {
                let arguments = from_document(tool.input())?;
                if tool.tool_use_id().is_empty() || tool.name().is_empty() || !arguments.is_object()
                {
                    return Err(anyhow!("invalid Bedrock tool call"));
                }
                completion.tool_calls.push(ToolCall {
                    id: tool.tool_use_id().into(),
                    name: tool.name().into(),
                    arguments,
                });
            }
            _ => {}
        }
    }
    Ok(completion)
}

pub(super) fn check_stop(stop: &StopReason) -> Result<()> {
    match stop.as_str() {
        "end_turn" | "tool_use" | "stop_sequence" => Ok(()),
        reason @ ("max_tokens" | "model_context_window_exceeded") => {
            Err(LlmError::incomplete(reason).into())
        }
        _ => Err(anyhow!(
            "Bedrock response did not complete: {}",
            stop.as_str()
        )),
    }
}

/// Bedrock counts cached input apart from the input tokens.
pub(super) fn token_usage(usage: &aws_sdk_bedrockruntime::types::TokenUsage) -> Result<TokenUsage> {
    let cached =
        |tokens: Option<i32>| u64::try_from(tokens.unwrap_or(0)).context("negative cache usage");
    let cache_read_tokens = cached(usage.cache_read_input_tokens())?;
    let cache_write_tokens = cached(usage.cache_write_input_tokens())?;
    let input: u64 = usage
        .input_tokens()
        .try_into()
        .context("negative input usage")?;
    Ok(TokenUsage {
        input_tokens: input + cache_read_tokens + cache_write_tokens,
        cache_read_tokens,
        cache_write_tokens,
        output_tokens: usage
            .output_tokens()
            .try_into()
            .context("negative output usage")?,
        total_tokens: usage
            .total_tokens()
            .try_into()
            .context("negative total usage")?,
    })
}

fn to_document(value: Value) -> Document {
    match value {
        Value::Null => Document::Null,
        Value::Bool(v) => Document::Bool(v),
        Value::String(v) => Document::String(v),
        Value::Array(v) => Document::Array(v.into_iter().map(to_document).collect()),
        Value::Object(v) => {
            Document::Object(v.into_iter().map(|(k, v)| (k, to_document(v))).collect())
        }
        Value::Number(v) => Document::Number(if let Some(v) = v.as_u64() {
            Number::PosInt(v)
        } else if let Some(v) = v.as_i64() {
            Number::NegInt(v)
        } else {
            Number::Float(v.as_f64().expect("JSON number"))
        }),
    }
}
fn from_document(doc: &Document) -> Result<Value> {
    Ok(match doc {
        Document::Null => Value::Null,
        Document::Bool(v) => Value::Bool(*v),
        Document::String(v) => Value::String(v.clone()),
        Document::Array(v) => Value::Array(v.iter().map(from_document).collect::<Result<_>>()?),
        Document::Object(v) => Value::Object(
            v.iter()
                .map(|(k, v)| Ok((k.clone(), from_document(v)?)))
                .collect::<Result<_>>()?,
        ),
        Document::Number(Number::PosInt(v)) => (*v).into(),
        Document::Number(Number::NegInt(v)) => (*v).into(),
        Document::Number(Number::Float(v)) => serde_json::Number::from_f64(*v)
            .context("non-finite tool argument")?
            .into(),
    })
}
