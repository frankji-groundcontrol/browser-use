//! What goes on the wire: defaults, tools, replayed turns and cache marks.
use serde_json::{json, Value};

use crate::completion::{build_request, parse_completion};
use crate::error::Sent;
use crate::stream::StreamState;
use crate::test_server::{client_with, json_ok, reply, sent_bodies, serve, sse, Reply};
use crate::{
    message, message_with_image, Completion, CompletionRequest, ConversationMessage, LlmApi,
    LlmConfig, LlmError, LlmErrorKind, ToolCall, ToolChoice, ToolDefinition,
};

const HTTP_APIS: [LlmApi; 3] = [
    LlmApi::OpenAiResponses,
    LlmApi::OpenAiChat,
    LlmApi::AnthropicMessages,
];

fn empty_answer(api: LlmApi) -> &'static str {
    match api {
        LlmApi::OpenAiChat => r#"{"choices":[{"message":{"content":"ok"}}]}"#,
        LlmApi::AnthropicMessages => r#"{"content":[{"type":"text","text":"ok"}]}"#,
        _ => r#"{"status":"completed","output":[]}"#,
    }
}

/// The body one `chat` call sends with these extra variables set.
async fn body_with(api: LlmApi, extra: &[(&str, &str)]) -> Value {
    let (base, requests) = serve(vec![json_ok(empty_answer(api))]);
    client_with(&base, api, extra)
        .chat(vec![message("system", "s"), message("user", "hi")])
        .await
        .unwrap();
    sent_bodies(&requests).remove(0)
}

#[tokio::test]
async fn nothing_is_sent_that_the_operator_did_not_set() {
    for api in HTTP_APIS {
        let body = body_with(api, &[]).await;
        for key in [
            "temperature",
            "max_tokens",
            "max_completion_tokens",
            "max_output_tokens",
            "reasoning",
            "reasoning_effort",
            "thinking",
            "output_config",
            "tools",
            "tool_choice",
            "include",
            "previous_response_id",
        ] {
            if (api, key) == (LlmApi::AnthropicMessages, "max_tokens") {
                assert_eq!(body[key], 16_384, "Anthropic requires a cap");
            } else {
                assert!(body.get(key).is_none(), "{api:?} sent {key}: {body}");
            }
        }
        let stored = (api == LlmApi::OpenAiResponses).then_some(&json!(false));
        assert_eq!(body.get("store"), stored, "{api:?}");
        assert!(!body.to_string().contains("cache_control"), "{body}");
    }
}

#[tokio::test]
async fn a_configured_cap_temperature_and_effort_reach_every_format() {
    let extra = [
        ("BROWSER_USE_LLM_MAX_TOKENS", "77"),
        ("BROWSER_USE_LLM_TEMPERATURE", "0.5"),
        ("BROWSER_USE_LLM_REASONING_EFFORT", "low"),
    ];
    for (api, cap) in [
        (LlmApi::OpenAiResponses, "max_output_tokens"),
        (LlmApi::OpenAiChat, "max_completion_tokens"),
        (LlmApi::AnthropicMessages, "max_tokens"),
    ] {
        let body = body_with(api, &extra).await;
        assert_eq!(
            (&body[cap], &body["temperature"]),
            (&json!(77), &json!(0.5)),
            "{api:?}"
        );
        match api {
            LlmApi::OpenAiResponses => assert_eq!(body["reasoning"], json!({"effort": "low"})),
            LlmApi::OpenAiChat => assert_eq!(body["reasoning_effort"], "low"),
            _ => {
                assert_eq!(body["thinking"], json!({"type": "adaptive"}));
                assert_eq!(body["output_config"], json!({"effort": "low"}));
            }
        }
    }
}

fn config(api: LlmApi, base_url: &str, model: &str) -> LlmConfig {
    LlmConfig {
        api_key: "k".into(),
        base_url: base_url.into(),
        model: model.into(),
        api,
        temperature: None,
        max_tokens: None,
        reasoning_effort: None,
    }
}

fn lookup() -> ToolDefinition {
    ToolDefinition {
        name: "lookup".into(),
        description: "Look up".into(),
        parameters: json!({"type": "object", "properties": {"q": {"type": "string"}}}),
    }
}

/// A conversation as a tool loop sends it on its second turn: `turn` made two
/// calls, one of which returned a picture.
fn second_turn(turn: ConversationMessage) -> CompletionRequest {
    CompletionRequest {
        messages: vec![
            ConversationMessage::Chat(message("system", "Be precise")),
            ConversationMessage::Chat(message("user", "Look")),
            turn,
            ConversationMessage::Tool {
                call_id: "c1".into(),
                content: message_with_image("tool", "seen", &[1, 2, 3]).content,
            },
            ConversationMessage::Tool {
                call_id: "c2".into(),
                content: "found".into(),
            },
        ],
        tools: vec![lookup()],
        ..Default::default()
    }
}

fn two_calls(text: &str) -> ConversationMessage {
    let call = |id: &str| ToolCall {
        id: id.into(),
        name: "lookup".into(),
        arguments: json!({"q": "x"}),
    };
    ConversationMessage::Assistant {
        text: text.into(),
        tool_calls: vec![call("c1"), call("c2")],
        replay: vec![],
    }
}

#[test]
fn responses_turns_are_typed_by_role_and_tools_are_not_strict() {
    let config = config(LlmApi::OpenAiResponses, "https://gw.example/v1", "m");
    let body = build_request(&config, second_turn(two_calls("Looking"))).unwrap();
    let input = &body["input"];
    assert_eq!(input[0]["content"][0]["type"], "input_text");
    assert_eq!(
        input[2],
        json!({"role": "assistant", "content": [{"type": "output_text", "text": "Looking"}]})
    );
    assert_eq!(
        input[3],
        json!({"type": "function_call", "call_id": "c1", "name": "lookup", "arguments": "{\"q\":\"x\"}"})
    );
    assert_eq!(
        input[5]["output"],
        json!([
            {"type": "input_text", "text": "seen"},
            {"type": "input_image", "image_url": "data:image/jpeg;base64,AQID"},
        ])
    );
    assert_eq!(
        input[6],
        json!({"type": "function_call_output", "call_id": "c2", "output": "found"})
    );
    assert_eq!(body["tools"][0]["strict"], false);
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    // A turn of tool calls alone has no message item, and a plain assistant
    // message is output too.
    let body = build_request(&config, second_turn(two_calls(""))).unwrap();
    assert_eq!(body["input"][2]["type"], "function_call");
    let body = build_request(&config, vec![message("assistant", "prior")].into()).unwrap();
    assert_eq!(body["input"][0]["content"][0]["type"], "output_text");
}

#[test]
fn chat_tool_images_follow_the_group_of_results() {
    let config = config(LlmApi::OpenAiChat, "https://gw.example/v1", "m");
    let mut request = second_turn(two_calls(""));
    request
        .messages
        .push(ConversationMessage::Chat(message("user", "Go on")));
    let body = build_request(&config, request).unwrap();
    let messages = body["messages"].as_array().unwrap();
    let roles: Vec<_> = messages
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        [
            "system",
            "user",
            "assistant",
            "tool",
            "tool",
            "user",
            "user"
        ]
    );
    assert_eq!(messages[2]["content"], Value::Null);
    assert_eq!(
        messages[2]["tool_calls"][1]["function"],
        json!({"name": "lookup", "arguments": "{\"q\":\"x\"}"})
    );
    assert_eq!(
        messages[3],
        json!({"role": "tool", "tool_call_id": "c1", "content": "seen"})
    );
    assert_eq!(messages[5]["content"][1]["type"], "image_url");
    assert!(body["tools"][0]["function"].get("strict").is_none());
}

#[test]
fn anthropic_results_share_one_user_turn_and_no_text_block_is_empty() {
    let config = config(LlmApi::AnthropicMessages, "https://gw.example/v1", "claude");
    let body = build_request(&config, second_turn(two_calls(""))).unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert_eq!(
        messages[1]["content"][0],
        json!({"type": "tool_use", "id": "c1", "name": "lookup", "input": {"q": "x"}})
    );
    let results = messages[2]["content"].as_array().unwrap();
    assert_eq!(
        (
            results.len(),
            &results[0]["tool_use_id"],
            &results[1]["tool_use_id"]
        ),
        (2, &json!("c1"), &json!("c2"))
    );
    assert_eq!(
        results[0]["content"][1]["source"],
        json!({"type": "base64", "media_type": "image/jpeg", "data": "AQID"})
    );
    assert!(body["tools"][0].get("strict").is_none());

    // Several system messages are joined, and any other role is the user's.
    let request = vec![
        message("system", "first"),
        message("system", "second"),
        message("tool", "hi"),
    ];
    let body = build_request(&config, request.into()).unwrap();
    assert_eq!(
        (&body["system"], &body["messages"][0]["role"]),
        (&json!("first\n\nsecond"), &json!("user"))
    );
}

#[test]
fn a_required_tool_is_forced_only_where_the_model_can_be() {
    let mut request = second_turn(two_calls(""));
    let choice = |config: &LlmConfig, request: &CompletionRequest| {
        build_request(config, request.clone())
            .unwrap()
            .get("tool_choice")
            .cloned()
    };
    let mut claude = config(LlmApi::AnthropicMessages, "https://gw.example/v1", "claude");
    for api in HTTP_APIS {
        assert_eq!(
            choice(&config(api, "https://gw.example/v1", "m"), &request),
            None
        );
    }
    request.tool_choice = ToolChoice::Required;
    for api in [LlmApi::OpenAiResponses, LlmApi::OpenAiChat] {
        assert_eq!(
            choice(&config(api, "https://gw.example/v1", "m"), &request),
            Some(json!("required"))
        );
    }
    assert_eq!(choice(&claude, &request), Some(json!({"type": "any"})));
    claude.reasoning_effort = Some("low".into());
    assert_eq!(choice(&claude, &request), None);
}

#[test]
fn claude_is_cached_at_three_places_and_nothing_else_is() {
    let marks = |api, base: &str, model: &str| {
        let body = build_request(&config(api, base, model), second_turn(two_calls(""))).unwrap();
        (body.to_string().matches("cache_control").count(), body)
    };
    let ephemeral = json!({"type": "ephemeral"});
    let (count, body) = marks(
        LlmApi::AnthropicMessages,
        "https://gw.example/v1",
        "claude-x",
    );
    assert_eq!(count, 3);
    assert_eq!(body["system"][0]["cache_control"], ephemeral);
    assert_eq!(body["tools"][0]["cache_control"], ephemeral);
    assert_eq!(
        body["messages"][2]["content"][1]["cache_control"],
        ephemeral
    );

    let openrouter = "https://openrouter.ai/api/v1";
    let (count, body) = marks(
        LlmApi::OpenAiChat,
        openrouter,
        "anthropic/Claude-Sonnet-4.6",
    );
    assert_eq!(count, 3);
    assert_eq!(body["tools"][0]["cache_control"], ephemeral);
    assert_eq!(
        body["messages"][0]["content"],
        json!([{"type": "text", "text": "Be precise", "cache_control": ephemeral}])
    );
    assert_eq!(
        body["messages"].as_array().unwrap().last().unwrap()["content"][1]["cache_control"],
        ephemeral
    );

    for (api, base, model) in [
        (LlmApi::OpenAiChat, openrouter, "deepseek/deepseek-v3.2"),
        (LlmApi::OpenAiChat, "https://gw.example/v1", "claude-x"),
        (LlmApi::OpenAiResponses, "https://gw.example/v1", "claude-x"),
    ] {
        assert_eq!(marks(api, base, model).0, 0, "{base} {model}");
    }
}

/// Answers once with `first`, then sends the reply back in a second request and
/// returns that request's body.
async fn replayed(api: LlmApi, first: Reply) -> (Completion, Value) {
    let (base, requests) = serve(vec![first, json_ok(empty_answer(api))]);
    let client = client_with(&base, api, &[]);
    let mut request: CompletionRequest = vec![message("user", "Look")].into();
    request.tools = vec![lookup()];
    let completion = client.complete(request.clone()).await.unwrap();
    request.messages.push(completion.clone().into());
    request.messages.push(ConversationMessage::Tool {
        call_id: "c1".into(),
        content: "found".into(),
    });
    client.complete(request).await.unwrap();
    (completion, sent_bodies(&requests).remove(1))
}

#[tokio::test]
async fn reasoning_goes_back_as_the_provider_sent_it() {
    let sealed =
        json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "sealed-1"});
    let said = json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed", "phase": "commentary", "content": [{"type": "output_text", "text": "Looking", "annotations": []}]});
    let call = json!({"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "lookup", "arguments": "{\"q\": \"x\"}", "status": "completed"});
    let unsealed = json!({"type": "reasoning", "id": "rs_0", "summary": []});
    let output = json!([unsealed, sealed, said, call]);
    let whole = json_ok(json!({"status": "completed", "output": output}).to_string());
    // The same reply as events, from a gateway that leaves `output` empty at the end.
    let mut events: Vec<Value> = output
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(index, item)| json!({"type": "response.output_item.done", "output_index": index, "item": item}))
        .collect();
    events.push(
        json!({"type": "response.completed", "response": {"status": "completed", "output": []}}),
    );
    let streamed: String = events
        .iter()
        .map(|event| format!("event: x\ndata: {event}\n\n"))
        .collect();
    for reply in [whole, sse(streamed)] {
        let (completion, body) = replayed(LlmApi::OpenAiResponses, reply).await;
        assert_eq!(completion.text, "Looking");
        assert_eq!(completion.tool_calls[0].arguments, json!({"q": "x"}));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 5, "{input:?}");
        assert_eq!(input[1], sealed);
        assert_eq!(
            (&input[2]["phase"], input[2].get("id")),
            (&json!("commentary"), None)
        );
        assert_eq!(
            (&input[3]["arguments"], input[3].get("id")),
            (&json!("{\"q\": \"x\"}"), None)
        );
    }

    let content = json!([
        {"type": "thinking", "thinking": "hmm", "signature": "signed"},
        {"type": "text", "text": ""},
        {"type": "tool_use", "id": "c1", "name": "lookup", "input": {"q": "x"}},
    ]);
    let reply = json_ok(json!({"content": content, "stop_reason": "tool_use"}).to_string());
    let (_, body) = replayed(LlmApi::AnthropicMessages, reply).await;
    assert_eq!(
        body["messages"][1]["content"],
        json!([content[0], content[2]])
    );

    let turn = json!({"content": null, "reasoning_content": "hmm", "tool_calls": [{"id": "c1", "function": {"name": "lookup", "arguments": ""}}]});
    let reply = json_ok(json!({"choices": [{"message": turn}]}).to_string());
    let (_, body) = replayed(LlmApi::OpenAiChat, reply).await;
    assert_eq!(body["messages"][1]["reasoning_content"], "hmm");
    assert_eq!(
        body["messages"][1]["tool_calls"][0]["function"]["arguments"],
        "{}"
    );

    // Gemini refuses a call that comes back without the signature beside it.
    let signed = json!([
        {"id": "c1", "type": "function", "function": {"name": "lookup", "arguments": "{}"}, "extra_content": {"google": {"thought_signature": "signed"}}},
        {"id": "c2", "type": "function", "function": {"name": "lookup", "arguments": "{}"}},
    ]);
    let turn = json!({"content": null, "tool_calls": signed});
    let reply = json_ok(json!({"choices": [{"message": turn}]}).to_string());
    let (_, body) = replayed(LlmApi::OpenAiChat, reply).await;
    assert_eq!(body["messages"][1]["tool_calls"], signed);
}

#[tokio::test]
async fn reasoning_the_provider_cannot_read_is_left_out_of_every_later_request() {
    let reasoning = |id: &str| json!({"type": "reasoning", "id": id, "summary": [], "encrypted_content": "sealed"});
    let unreadable = json!({"error": {"code": "invalid_encrypted_content", "message": "The encrypted content for item rs_1 could not be verified."}});
    let done = || json_ok(empty_answer(LlmApi::OpenAiResponses));
    let (base, requests) = serve(vec![
        reply("400 Bad Request", unreadable.to_string()),
        done(),
        done(),
    ]);
    let client = client_with(&base, LlmApi::OpenAiResponses, &[]);
    let request = second_turn(ConversationMessage::Assistant {
        text: String::new(),
        tool_calls: vec![],
        replay: vec![reasoning("rs_1"), reasoning("rs_2")],
    });
    for _ in 0..2 {
        client.complete(request.clone()).await.unwrap();
    }
    let sent: Vec<bool> = sent_bodies(&requests)
        .iter()
        .map(|body| {
            assert!(body.to_string().contains("rs_2"));
            body.to_string().contains("rs_1")
        })
        .collect();
    assert_eq!(sent, [true, false, false]);

    // OpenAI's models without reasoning refuse the request for it.
    let refused = json!({"error": {"message": "Encrypted content is not supported with this model.", "param": "include"}});
    let (base, requests) = serve(vec![reply("400 Bad Request", refused.to_string()), done()]);
    client_with(&base, LlmApi::OpenAiResponses, &[])
        .complete(request)
        .await
        .unwrap();
    let bodies = sent_bodies(&requests);
    assert!(bodies[0].get("include").is_some() && bodies[1].get("include").is_none());
}

fn parsed(api: LlmApi, body: Value) -> Result<Completion, LlmError> {
    parse_completion(api, &body.to_string(), Sent::default()).map_err(LlmError::from)
}

#[test]
fn usage_counts_cached_input_once_on_every_format() {
    for (api, body) in [
        (
            LlmApi::OpenAiResponses,
            json!({"output": [], "usage": {"input_tokens": 105, "output_tokens": 7, "input_tokens_details": {"cached_tokens": 90}}}),
        ),
        (
            LlmApi::OpenAiChat,
            json!({"choices": [{"message": {}}], "usage": {"prompt_tokens": 105, "completion_tokens": 7, "prompt_tokens_details": {"cached_tokens": 90}}}),
        ),
        (
            LlmApi::AnthropicMessages,
            json!({"content": [{"type": "text", "text": "x"}], "usage": {"input_tokens": 10, "output_tokens": 7, "cache_read_input_tokens": 90, "cache_creation_input_tokens": 5}}),
        ),
    ] {
        let usage = parsed(api, body).unwrap().usage.unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.total_tokens,
                usage.cache_read_tokens
            ),
            (105, 7, 112, 90),
            "{api:?}"
        );
        assert_eq!(
            usage.cache_write_tokens,
            if api == LlmApi::AnthropicMessages {
                5
            } else {
                0
            }
        );
    }
}

#[test]
fn a_reply_at_the_output_limit_is_a_typed_error_on_every_format() {
    for (api, body, reason) in [
        (
            LlmApi::OpenAiResponses,
            json!({"status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"}, "output": [{"type": "message", "content": [{"type": "output_text", "text": "{\"action\":\"cli"}]}]}),
            "max_output_tokens",
        ),
        (
            LlmApi::OpenAiChat,
            json!({"choices": [{"message": {"content": "{\"action\":\"cli"}, "finish_reason": "length"}]}),
            "length",
        ),
        (
            LlmApi::AnthropicMessages,
            json!({"content": [{"type": "text", "text": "{\"action\":\"cli"}], "stop_reason": "max_tokens"}),
            "max_tokens",
        ),
    ] {
        let error = parsed(api, body).unwrap_err();
        assert_eq!(error.kind, LlmErrorKind::OutputCap);
        assert!(
            error.to_string().contains(reason) && error.to_string().contains("truncated"),
            "{error}"
        );
    }
}

#[test]
fn a_reply_the_provider_withheld_is_never_an_answer() {
    let part = json!([{"type": "text", "text": "The first three rows are"}]);
    let details = json!({"type": "refusal", "category": "cyber", "explanation": "It could enable cyber harm."});
    for (api, body, reason) in [
        (
            LlmApi::OpenAiChat,
            json!({"choices": [{"message": {"content": "The first three rows are"}, "finish_reason": "content_filter"}]}),
            "content_filter",
        ),
        (
            LlmApi::AnthropicMessages,
            json!({"content": part, "stop_reason": "refusal", "stop_details": details}),
            "It could enable cyber harm.",
        ),
        (
            LlmApi::AnthropicMessages,
            json!({"content": [], "stop_reason": "refusal", "stop_details": null}),
            "refusal",
        ),
    ] {
        let error = parsed(api, body).unwrap_err();
        // Not `InvalidReply`: the same request would be refused again.
        assert_eq!(error.kind, LlmErrorKind::Other, "{error}");
        assert!(error.to_string().contains(reason), "{error}");
    }
    let mut state = StreamState::new(LlmApi::AnthropicMessages, Sent::default());
    let end = json!({"type": "message_delta", "delta": {"stop_reason": "refusal", "stop_details": details}});
    let error = state.event(&end.to_string(), &mut |_| {}).unwrap_err();
    assert!(error.to_string().contains("cyber harm"), "{error}");
}

#[test]
fn replies_are_read_whatever_surrounds_the_answer() {
    let responses = json!({"status": "completed", "output": [
        {"type": "reasoning", "content": [{"type": "reasoning_text", "text": "thinking..."}]},
        {"type": "message", "content": [{"type": "output_text", "text": "one "}, {"type": "output_text", "text": "two"}]}]});
    let anthropic = json!({"content": [{"type": "thinking", "thinking": "hmm"}, {"type": "text", "text": "one "}, {"type": "text", "text": "two"}]});
    assert_eq!(
        parsed(LlmApi::OpenAiResponses, responses).unwrap().text,
        "one two"
    );
    assert_eq!(
        parsed(LlmApi::AnthropicMessages, anthropic).unwrap().text,
        "one two"
    );
    // Reasoning models, refusals and content filters send a null content.
    let null = json!({"choices": [{"message": {"content": null}}]});
    assert_eq!(parsed(LlmApi::OpenAiChat, null).unwrap().text, "");
    assert_eq!(
        parsed(
            LlmApi::OpenAiResponses,
            json!({"status": "completed", "output": []})
        )
        .unwrap()
        .text,
        ""
    );
    for (api, body) in [
        (LlmApi::OpenAiChat, json!({"choices": []})),
        (LlmApi::OpenAiResponses, json!({})),
        (LlmApi::AnthropicMessages, json!({"content": []})),
    ] {
        assert!(parsed(api, body).is_err(), "{api:?}");
    }
    // The model can be told about a tool call it got wrong.
    for arguments in ["[1]", "{\"q\":"] {
        let body = json!({"choices": [{"message": {"tool_calls": [{"id": "c", "function": {"name": "lookup", "arguments": arguments}}]}}]});
        assert_eq!(
            parsed(LlmApi::OpenAiChat, body).unwrap_err().kind,
            LlmErrorKind::InvalidReply
        );
    }
}
