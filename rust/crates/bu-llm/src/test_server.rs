//! A scripted HTTP endpoint for client tests.
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::Value;

use crate::{LlmApi, LlmClient, LlmConfig};

#[derive(Clone)]
pub(crate) struct Reply {
    pub(crate) status: &'static str,
    pub(crate) content_type: &'static str,
    pub(crate) headers: Vec<(&'static str, String)>,
    pub(crate) body: String,
    /// Promise more bytes than are sent, so the connection breaks mid-body.
    pub(crate) cut: bool,
    /// Wait before the head, then between blank-line separated parts of the body.
    pub(crate) pace: (Duration, Duration),
}

pub(crate) fn reply(status: &'static str, body: impl Into<String>) -> Reply {
    Reply {
        status,
        content_type: "application/json",
        headers: vec![],
        body: body.into(),
        cut: false,
        pace: (Duration::ZERO, Duration::ZERO),
    }
}

pub(crate) fn json_ok(body: impl Into<String>) -> Reply {
    reply("200 OK", body)
}

pub(crate) fn sse(body: impl Into<String>) -> Reply {
    Reply {
        content_type: "text/event-stream",
        ..json_ok(body)
    }
}

impl Reply {
    pub(crate) fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

/// Serves `replies` in order, returning the base URL and the raw request
/// (request line + headers + body) each attempt actually sent.
pub(crate) fn serve(replies: Vec<Reply>) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for reply in replies {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let raw = drain_request(&mut stream);
            let _ = tx.send(String::from_utf8_lossy(&raw).into_owned());
            thread::sleep(reply.pace.0);
            let _ = write!(
                stream,
                "HTTP/1.1 {}\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n",
                reply.status,
                reply.content_type,
                reply.body.len() + if reply.cut { 1000 } else { 0 },
            );
            for (name, value) in &reply.headers {
                let _ = write!(stream, "{name}: {value}\r\n");
            }
            let _ = write!(stream, "\r\n");
            for part in reply.body.split_inclusive("\n\n") {
                let _ = stream.write_all(part.as_bytes());
                thread::sleep(reply.pace.1);
            }
        }
    });
    (base_url, rx)
}

pub(crate) fn sent_bodies(requests: &mpsc::Receiver<String>) -> Vec<Value> {
    requests
        .try_iter()
        .map(|raw| serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap())
        .collect()
}

/// A client configured the way an operator would, from variables.
pub(crate) fn client_with(base_url: &str, api: LlmApi, extra: &[(&str, &str)]) -> LlmClient {
    let api = match api {
        LlmApi::OpenAiResponses => "openai-responses",
        LlmApi::OpenAiChat => "openai-chat",
        LlmApi::AnthropicMessages => "anthropic-messages",
        #[cfg(feature = "bedrock")]
        LlmApi::Bedrock => "bedrock",
    };
    let mut vars = vec![
        ("BROWSER_USE_LLM_API_KEY", "secret-key"),
        ("BROWSER_USE_LLM_BASE_URL", base_url),
        ("BROWSER_USE_LLM_MODEL", "test-model"),
        ("BROWSER_USE_LLM_API", api),
    ];
    vars.extend(extra);
    let config = LlmConfig::resolve(
        |key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_owned())
        },
        None,
    )
    .unwrap();
    LlmClient::new(config).unwrap()
}

pub(crate) fn drain_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let Ok(read) = stream.read(&mut chunk) else {
            break;
        };
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buffer[..end]);
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if buffer.len() >= end + 4 + content_length {
                break;
            }
        }
    }
    buffer
}
