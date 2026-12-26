//! What a client may say before `initialize`.

use std::io;

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

/// Answers until `initialize` arrives and returns that line unanswered, or whatever else rmcp
/// has to deal with. Clients of protocol 2026-07-28 ask `server/discover` first and fall back to
/// `initialize` on an error; rmcp 2 ends the server instead.
pub(crate) async fn until_initialize(
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
) -> io::Result<Vec<u8>> {
    loop {
        let mut line = Vec::new();
        input.read_until(b'\n', &mut line).await?;
        let message: Value = serde_json::from_slice(&line).unwrap_or_default();
        let mut answer = match message["method"].as_str() {
            None | Some("initialize") => return Ok(line),
            Some("ping") => json!({"result": {}}),
            Some(_) => json!({"error": {"code": -32601, "message": "Method not found"}}),
        };
        // One without an id is a notification.
        if let Some(id) = message.get("id") {
            answer["jsonrpc"] = json!("2.0");
            answer["id"] = id.clone();
            output.write_all(format!("{answer}\n").as_bytes()).await?;
            output.flush().await?;
        }
    }
}
