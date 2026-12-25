//! A scripted model behind a real HTTP endpoint, speaking the three HTTP wire formats.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
};

use bu_llm::{LlmApi, LlmClient, LlmConfig, LlmProvider};
use serde_json::{json, Value};

pub(crate) enum Reply {
    Calls(Vec<(&'static str, Value)>),
    /// Text beside one call.
    Says(&'static str, &'static str, Value),
    Text(String),
    Fails(u16, &'static str),
    /// Fails for now, and asks for a longer wait than the client makes.
    Busy(u16),
    /// A 200 with this body.
    Raw(Value),
    /// Takes the request and never answers it.
    Silence,
}

pub(crate) fn python(code: impl Into<String>) -> Reply {
    Reply::Calls(vec![("python", json!({ "code": code.into() }))])
}

pub(crate) fn finish(result: &str) -> Reply {
    Reply::Calls(vec![(
        "finish",
        json!({ "result": result, "success": true }),
    )])
}

pub(crate) struct Model {
    pub provider: LlmProvider,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl Model {
    pub fn new(script: Vec<Reply>) -> Self {
        Self::speaking(LlmApi::OpenAiResponses, script)
    }

    /// Claude, which signs the thinking in a reply together with all it was sent, and refuses a
    /// request that brings the thinking back and changed any of that.
    pub fn claude(script: Vec<Reply>) -> Self {
        Self::start(LlmApi::AnthropicMessages, true, script)
    }

    /// Answers the script in order. A request after its end is recorded and refused.
    pub fn speaking(api: LlmApi, script: Vec<Reply>) -> Self {
        Self::start(api, false, script)
    }

    fn start(api: LlmApi, signs: bool, script: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = LlmConfig {
            api_key: "test-key".to_owned(),
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            model: "mock-model".to_owned(),
            api,
            temperature: None,
            max_tokens: None,
            reasoning_effort: Some("high".to_owned()),
        };
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            let mut script = script.into_iter();
            for (n, stream) in listener.incoming().enumerate() {
                let mut stream = stream.unwrap();
                let request = read_body(&mut stream);
                recorded.lock().unwrap().push(request.clone());
                let mut retry = "";
                let broken = signs.then(|| broken_thinking(&request)).flatten();
                let reply = match broken {
                    Some(at) => (
                        400,
                        json!({"type": "error", "error": {"type": "invalid_request_error", "message": format!("messages.{at}.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation.")}}),
                    ),
                    None => match script.next() {
                        Some(Reply::Silence) => {
                            held.push(stream);
                            continue;
                        }
                        Some(Reply::Fails(status, message)) => {
                            (status, json!({"error": {"message": message}}))
                        }
                        Some(Reply::Busy(status)) => {
                            retry = "retry-after: 61\r\n";
                            (status, json!({"error": {"message": "busy"}}))
                        }
                        Some(Reply::Raw(body)) => (200, body),
                        Some(Reply::Text(text)) => (200, answer(api, n, &text, vec![])),
                        Some(Reply::Calls(calls)) => (200, answer(api, n, "", calls)),
                        Some(Reply::Says(text, name, arguments)) => {
                            (200, answer(api, n, text, vec![(name, arguments)]))
                        }
                        None => (400, json!({"error": {"message": "the script is over"}})),
                    },
                };
                let (status, mut body) = reply;
                if let (true, Some(content)) = (signs, body["content"].as_array_mut()) {
                    let end = request["messages"].as_array().unwrap().len();
                    content.insert(0, json!({"type": "thinking", "thinking": "", "signature": signature(&request, end)}));
                }
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{retry}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            provider: LlmProvider::Http(LlmClient::new(config).unwrap()),
            requests,
        }
    }

    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

/// What Claude signs with a thinking block that comes before message `at`: the system prompt, the
/// tools, the messages up to there, and the thinking block before it.
/// https://platform.claude.com/docs/en/build-with-claude/preserved-thinking/prefix-checks
fn signature(request: &Value, at: usize) -> String {
    let mut messages = request["messages"].as_array().unwrap()[..at].to_vec();
    let mut last = Value::Null;
    for message in &mut messages {
        let content = message["content"].as_array_mut().unwrap();
        content.retain(|block| {
            block["type"] != "thinking" || {
                last = block["signature"].clone();
                false
            }
        });
        for block in content {
            block.as_object_mut().unwrap().remove("cache_control");
        }
    }
    let mut hasher = DefaultHasher::new();
    json!([request["system"], request["tools"], messages, last])
        .to_string()
        .hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

/// The first message whose thinking no longer fits what comes before it.
fn broken_thinking(request: &Value) -> Option<usize> {
    let messages = request["messages"].as_array().unwrap();
    (0..messages.len()).find(|&at| {
        let mut content = messages[at]["content"].as_array().unwrap().iter();
        content.any(|block| {
            block["type"] == "thinking" && block["signature"] != signature(request, at)
        })
    })
}

/// Every reply reports 10 input tokens, 4 of them cached, and 1 output token.
fn answer(api: LlmApi, n: usize, text: &str, calls: Vec<(&str, Value)>) -> Value {
    let calls = calls
        .into_iter()
        .enumerate()
        .map(|(i, (name, arguments))| (format!("call-{n}-{i}"), name, arguments));
    match api {
        LlmApi::OpenAiChat => {
            let calls: Vec<Value> = calls
                .map(|(id, name, arguments)| json!({"id": id, "type": "function", "function": {"name": name, "arguments": arguments.to_string()}}))
                .collect();
            let mut message = json!({"role": "assistant", "content": text});
            if !calls.is_empty() {
                message["tool_calls"] = json!(calls);
            }
            json!({
                "choices": [{"message": message, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 1, "prompt_tokens_details": {"cached_tokens": 4}},
            })
        }
        LlmApi::AnthropicMessages => {
            let mut content = vec![json!({"type": "text", "text": text})];
            content.extend(calls.map(|(id, name, arguments)| json!({"type": "tool_use", "id": id, "name": name, "input": arguments})));
            json!({
                "content": content,
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 6, "cache_read_input_tokens": 4, "output_tokens": 1},
            })
        }
        _ => {
            let mut output = vec![
                json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}),
            ];
            output.extend(calls.map(|(id, name, arguments)| json!({"type": "function_call", "call_id": id, "name": name, "arguments": arguments.to_string()})));
            json!({
                "status": "completed",
                "output": output,
                "usage": {"input_tokens": 10, "output_tokens": 1, "input_tokens_details": {"cached_tokens": 4}},
            })
        }
    }
}

fn read_body(stream: &mut TcpStream) -> Value {
    let mut received = Vec::new();
    let mut chunk = [0_u8; 65536];
    loop {
        let read = stream.read(&mut chunk).unwrap();
        assert_ne!(read, 0, "the request ended early");
        received.extend_from_slice(&chunk[..read]);
        let Some(head) = received.windows(4).position(|part| part == b"\r\n\r\n") else {
            continue;
        };
        let headers = String::from_utf8_lossy(&received[..head]).to_ascii_lowercase();
        let length: usize = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .expect("a length")
            .trim()
            .parse()
            .unwrap();
        if received.len() >= head + 4 + length {
            return serde_json::from_slice(&received[head + 4..]).unwrap();
        }
    }
}
