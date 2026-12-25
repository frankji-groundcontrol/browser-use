//! A local HTTP server for tests: fixed answers per path, with every request recorded.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

pub(crate) struct Answer {
    head: String,
    body: Vec<u8>,
    /// Between the headers and the body.
    delay: Duration,
}

pub(crate) fn html(body: impl Into<String>) -> Answer {
    answer(
        "200 OK",
        "Content-Type: text/html; charset=utf-8",
        body.into(),
    )
}

pub(crate) fn redirect(to: &str) -> Answer {
    answer("302 Found", &format!("Location: {to}"), "")
}

pub(crate) fn answer(status: &str, headers: &str, body: impl Into<Vec<u8>>) -> Answer {
    let body = body.into();
    let head = format!(
        "HTTP/1.1 {status}\r\n{headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    Answer {
        head,
        body,
        delay: Duration::ZERO,
    }
}

impl Answer {
    pub fn after(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

pub(crate) struct Server {
    pub port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    task: JoinHandle<()>,
}

impl Server {
    /// `route` maps a request path to its answer; `None` is a 404.
    pub async fn start(route: impl Fn(&str) -> Option<Answer> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (seen, route) = (requests.clone(), Arc::new(route));
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (seen, route) = (seen.clone(), route.clone());
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buffer = [0; 4096];
                    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                        match socket.read(&mut buffer).await {
                            Ok(1..) => request.extend_from_slice(&buffer),
                            _ => return,
                        }
                    }
                    let request = String::from_utf8_lossy(&request)
                        .trim_end_matches('\0')
                        .to_owned();
                    let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
                    seen.lock().unwrap().push(request);
                    let answer =
                        route(&path).unwrap_or_else(|| answer("404 Not Found", "X: y", "nope"));
                    let _ = socket.write_all(answer.head.as_bytes()).await;
                    let _ = socket.flush().await;
                    tokio::time::sleep(answer.delay).await;
                    let _ = socket.write_all(&answer.body).await;
                });
            }
        });
        Self {
            port,
            requests,
            task,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// The same server under another host name, which Chrome treats as another site.
    #[cfg(feature = "live-chrome")]
    pub fn other_site(&self, path: &str) -> String {
        format!("http://localhost:{}{path}", self.port)
    }

    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
