//! What more than one of the live tests needs.

use std::{path::PathBuf, time::Duration};

use chromiumoxide::browser::{Browser, BrowserConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{discovery, BrowserSession};

/// A path, its content type with any further headers, and its body.
pub(crate) type Served = (&'static str, &'static str, &'static str);

/// Serves `pages` on this machine. Any other path gets the first one.
pub(crate) async fn serve(pages: &'static [Served]) -> anyhow::Result<u16> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 4096];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&request[..read]).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("/");
                let page = pages.iter().find(|page| page.0 == path);
                let (_, kind, body) = page.unwrap_or(&pages[0]);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nConnection: close\r\n\r\n{body}"
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    Ok(port)
}

/// What was said since the last time, once there is something.
pub(crate) async fn told(session: &BrowserSession) -> String {
    for _ in 0..50 {
        let told = session.take_notices();
        if !told.is_empty() {
            return told.join("\n");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    String::new()
}

/// Chrome as a person starts it, with no client connected but the one that attaches to it.
pub(crate) struct SomebodysChrome {
    browser: Browser,
    profile: PathBuf,
}

impl SomebodysChrome {
    pub(crate) async fn start() -> anyhow::Result<Self> {
        let chrome =
            discovery::chromium_path_from_env().or_else(discovery::find_playwright_chromium);
        let profile = std::env::temp_dir().join(format!("bu-somebodys-{}", std::process::id()));
        // Many Linux machines have no usable sandbox.
        let config = BrowserConfig::builder()
            .user_data_dir(&profile)
            .no_sandbox();
        let config = match chrome {
            Some(chrome) => config.chrome_executable(chrome),
            None => config,
        };
        let (browser, _) = Browser::launch(config.build().map_err(anyhow::Error::msg)?).await?;
        Ok(Self { browser, profile })
    }

    pub(crate) async fn attach(&self) -> anyhow::Result<BrowserSession> {
        BrowserSession::attach(self.browser.websocket_address()).await
    }

    pub(crate) async fn end(mut self, guest: BrowserSession) -> anyhow::Result<()> {
        guest.browser.write().await.close().await?;
        self.browser.wait().await?;
        Ok(std::fs::remove_dir_all(self.profile)?)
    }
}
