//! One raw DevTools WebSocket: any method, any session, per-call timeouts, every event.
//!
//! chromiumoxide cannot carry the REPL: its calls are capped at 30 s, cannot name a session, and
//! its `Page.navigate` waits for `load`.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};

use async_tungstenite::{
    tokio::connect_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Message},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

use crate::{json::parse, Failure};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, Value>>>>>;

/// What the connection tells its owner, in the order Chrome sent it.
pub(crate) enum Signal {
    Event {
        method: String,
        params: Value,
        session: Option<String>,
    },
    Closed,
}

pub(crate) struct Cdp {
    tx: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next: AtomicU64,
    closed: Arc<AtomicBool>,
    tasks: [JoinHandle<()>; 2],
}

impl Cdp {
    /// Connects to a browser-level WebSocket. The URL can carry a token, so no error names it.
    pub async fn connect(
        url: &str,
        on_signal: impl Fn(Signal) + Send + 'static,
    ) -> anyhow::Result<Self> {
        let config = WebSocketConfig {
            max_message_size: None,
            max_frame_size: None,
            ..Default::default()
        };
        let connect = connect_async_with_config(url, Some(config));
        let (socket, _) = tokio::time::timeout(Duration::from_secs(20), connect)
            .await
            .map_err(|_| anyhow::anyhow!("the browser did not accept a DevTools connection"))?
            .map_err(|_| anyhow::anyhow!("the browser refused a second DevTools connection"))?;
        let (mut sink, mut stream) = socket.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        let pending = Pending::default();
        let closed = Arc::new(AtomicBool::new(false));

        let writer = tokio::spawn(async move {
            while let Some(message) = rx.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
        });
        let reader = tokio::spawn({
            let (pending, closed, tx) = (pending.clone(), closed.clone(), tx.clone());
            async move {
                while let Some(Ok(message)) = stream.next().await {
                    let text = match message {
                        Message::Text(text) => text,
                        Message::Ping(data) => {
                            let _ = tx.send(Message::Pong(data));
                            continue;
                        }
                        Message::Close(_) => break,
                        _ => continue,
                    };
                    let Some(mut message) = parse(&text) else {
                        tracing::warn!("unreadable DevTools message dropped");
                        continue;
                    };
                    if let Some(id) = message["id"].as_u64() {
                        if let Some(reply) = lock(&pending).remove(&id) {
                            let _ = reply.send(match message.get_mut("error") {
                                Some(error) => Err(error.take()),
                                None => Ok(message["result"].take()),
                            });
                        }
                    } else if let Some(method) = message["method"].as_str() {
                        on_signal(Signal::Event {
                            method: method.to_owned(),
                            session: message["sessionId"].as_str().map(str::to_owned),
                            params: message["params"].take(),
                        });
                    }
                }
                closed.store(true, Ordering::SeqCst);
                lock(&pending).clear();
                on_signal(Signal::Closed);
            }
        });

        Ok(Self {
            tx,
            pending,
            next: AtomicU64::new(1),
            closed,
            tasks: [writer, reader],
        })
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Sends one command to exactly `session` (the browser when `None`). A call given up on stays
    /// queued in Chrome, as when a dialog holds it.
    pub async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (reply, response) = oneshot::channel();
        lock(&self.pending).insert(id, reply);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        // After the insert: a connection that closed in between has already cleared the map.
        if self.is_closed() || self.tx.send(Message::Text(message.to_string())).is_err() {
            lock(&self.pending).remove(&id);
            return Err(Failure::Lost);
        }
        match tokio::time::timeout(timeout, response).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(error))) => Err(too_deep(method, &error).unwrap_or(Failure::Cdp(error))),
            Ok(Err(_)) => Err(Failure::Lost),
            Err(_) => Err(Failure::Timeout(format!(
                "{method} timed out after {}s waiting for the browser",
                timeout.as_secs_f64()
            ))),
        }
    }
}

/// What to do when an answer nests deeper than [`parse`] reads (128 levels) or Chrome writes (300).
fn too_deep(method: &str, error: &Value) -> Option<Failure> {
    let why = error["message"].as_str()?;
    let limits = ["recursion limit exceeded", "stack limit exceeded"];
    if !limits.iter().any(|limit| why.contains(limit)) {
        return None;
    }
    let instead = if method.starts_with("DOM.") {
        "Read the page with js(...) or ask for a smaller depth. For every node, call cdp('DOM.enable'), then \
         cdp('DOM.getFlattenedDocument', depth=-1, pierce=True): a flat list, each node with its parentId \
         (a shadow root or a frame's document is inside its host)."
    } else {
        "Ask for less, or have the page return JSON.stringify(...) and json.loads() it."
    };
    Some(Failure::Runtime(format!(
        "{method}: the answer is nested too deep to read. {instead}"
    )))
}

impl Drop for Cdp {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
