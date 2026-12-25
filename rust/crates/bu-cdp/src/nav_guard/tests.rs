use std::time::Duration;

use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{BrowserPage, BrowserSession, UrlPolicy};

/// Answers every request with a small page.
async fn serve() -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = socket.read(&mut [0; 4096]).await;
                let page = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = socket.write_all(page.as_bytes()).await;
            });
        }
    });
    Ok(base)
}

fn loopback_only() -> UrlPolicy {
    UrlPolicy {
        allowed_domains: vec!["127.0.0.1".into()],
        ..Default::default()
    }
}

async fn arrives(page: &BrowserPage, url: &str) -> Result<()> {
    let arrived = tokio::time::timeout(Duration::from_secs(8), page.navigate(url)).await;
    arrived.with_context(|| format!("{url} waited for its answer"))??;
    Ok(())
}

/// Opening a tab holds the browser until the tab is set up, which can take long.
#[tokio::test]
async fn a_page_is_let_through_while_another_call_holds_the_browser() -> Result<()> {
    let base = serve().await?;
    let session = BrowserSession::launch_headless().await?;
    session.set_policy(loopback_only()).await;
    let page = session.primary_page().await?;
    let held = session.browser.read().await;
    arrives(&page, &base).await?;
    drop(held);
    session.close().await
}

/// What waits for an answer when the policy is lifted goes on, and nothing waits for ever.
#[tokio::test]
async fn pages_keep_loading_while_the_policy_changes_under_them() -> Result<()> {
    let base = serve().await?;
    let session = BrowserSession::launch_headless().await?;
    let page = session.primary_page().await?;
    let changing = async {
        loop {
            session.set_policy(loopback_only()).await;
            session.set_policy(UrlPolicy::default()).await;
        }
    };
    let loading = async {
        for n in 0..60 {
            arrives(&page, &format!("{base}/{n}")).await?;
        }
        anyhow::Ok(())
    };
    tokio::select! {
        done = loading => done,
        () = changing => unreachable!(),
    }?;
    assert_eq!(session.take_notices(), Vec::<String>::new());
    session.close().await
}
