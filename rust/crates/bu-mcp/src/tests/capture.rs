//! What `browser_screenshot` returns, and what it must leave alone.

use super::{call, data_url, BrowserUseMcpServer};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rmcp::model::ContentBlock;
use serde_json::{json, Value};

async fn shot(server: &BrowserUseMcpServer, mut arguments: Value) -> anyhow::Result<Vec<u8>> {
    arguments["format"] = json!("png");
    let result = server
        .call_browser_tool(call("browser_screenshot", arguments))
        .await?;
    match result.content.get(1) {
        Some(ContentBlock::Image(image)) => Ok(STANDARD.decode(&image.data)?),
        other => anyhow::bail!("no image: {other:?} {result:?}"),
    }
}

/// Width and height from a PNG's IHDR chunk.
fn size(png: &[u8]) -> (u32, u32) {
    let field = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    (field(16), field(20))
}

async fn open(html: &str) -> anyhow::Result<BrowserUseMcpServer> {
    let server = BrowserUseMcpServer::new();
    for (name, arguments) in [
        ("browser_navigate", json!({"url": data_url(html)})),
        (
            "browser_set_viewport",
            json!({"width": 1200, "height": 700}),
        ),
    ] {
        server.call_browser_tool(call(name, arguments)).await?;
    }
    Ok(server)
}

const TALL: &str =
    "<title>Tall</title><body style='margin:0'><div style='height:1000px;background:#f00'></div>\
    <div style='height:2000px;background:#00f'></div>";

#[tokio::test]
async fn full_and_max_dim_shape_the_image() -> anyhow::Result<()> {
    let server = open(TALL).await?;
    let full = size(&shot(&server, json!({"full": true})).await?);
    assert_eq!(full, (1200, 3000));
    assert_eq!(
        size(&shot(&server, json!({"full_page": true})).await?),
        full,
        "full and full_page mean the same"
    );
    assert_eq!(size(&shot(&server, json!({})).await?), (1200, 700));
    assert_eq!(
        size(&shot(&server, json!({"full": true, "max_dim": 5000})).await?),
        full,
        "never enlarged"
    );
    for max_dim in [600, 601, 777, 1] {
        let (width, height) =
            size(&shot(&server, json!({"full": true, "max_dim": max_dim})).await?);
        assert!(
            height <= max_dim && height + 1 >= max_dim,
            "{max_dim}: {height}"
        );
        assert!(
            (f64::from(width) - f64::from(height) * 0.4).abs() <= 1.0,
            "{max_dim}: {width}x{height}"
        );
    }
    let error = server
        .call_browser_tool(call("browser_screenshot", json!({"max_dim": 0})))
        .await
        .expect_err("max_dim starts at 1");
    assert!(error.message.contains("max_dim"), "{}", error.message);
    Ok(())
}

#[tokio::test]
async fn a_scaled_viewport_shot_shows_the_scrolled_part() -> anyhow::Result<()> {
    let server = open(TALL).await?;
    server
        .actor()
        .evaluate("window.scrollTo(0, 1500); true")
        .await?;
    // Equal colours encode to equal bytes, so compare with a page that is all that colour.
    let scrolled = shot(&server, json!({"max_dim": 300})).await?;
    let blue = open("<body style='background:#00f'>").await?;
    assert_eq!(scrolled, shot(&blue, json!({"max_dim": 300})).await?);
    Ok(())
}

#[tokio::test]
async fn a_full_page_shot_keeps_the_viewport_that_was_set() -> anyhow::Result<()> {
    let server = open(TALL).await?;
    server
        .call_browser_tool(call(
            "browser_set_viewport",
            json!({"width": 377, "height": 844}),
        ))
        .await?;
    let (width, height) = size(&shot(&server, json!({"full_page": true})).await?);
    assert_eq!((width, height), (377, 3000));
    assert_eq!(
        server.actor().evaluate("[innerWidth, innerHeight]").await?,
        json!([377, 844])
    );
    Ok(())
}
