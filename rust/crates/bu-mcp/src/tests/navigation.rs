//! Navigating to what is no page, and going back, through the MCP tools.

use super::{call, page_events::serve, text_content, BrowserUseMcpServer};
use rmcp::model::CallToolResult;
use serde_json::{json, Value};
use tokio::time::{timeout, Duration};

/// Each of these used to take 5 or 8 s, the budget for a page that is still loading.
async fn at_once(
    server: &BrowserUseMcpServer,
    name: &'static str,
    arguments: Value,
) -> anyhow::Result<CallToolResult> {
    let shown = format!("{name} {arguments}");
    let result = timeout(
        Duration::from_secs(4),
        server.call_browser_tool(call(name, arguments)),
    );
    Ok(result
        .await
        .map_err(|_| anyhow::anyhow!("{shown} took over 4 s"))??)
}

async fn two_pages() -> anyhow::Result<(String, BrowserUseMcpServer)> {
    let base = serve(&[
        ("/1", "", "200 OK", "<title>1</title><h1>Page 1</h1>"),
        ("/2", "", "200 OK", "<title>2</title><h1>Page 2</h1>"),
        ("/empty", "", "204 No Content", ""),
    ])
    .await?;
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": format!("{base}/1")}),
        ))
        .await?;
    Ok((base, server))
}

#[tokio::test]
async fn a_navigation_that_opens_no_page_fails_at_once_and_spares_the_next() -> anyhow::Result<()> {
    let (base, server) = two_pages().await?;
    let host = base.trim_start_matches("http://").to_owned();
    for (url, why) in [
        ("example.com".to_owned(), "start it with https://"),
        (String::new(), "start it with https://"),
        ("not a url".to_owned(), "start it with https://"),
        (host.clone() + "/2", "start it with https://"),
        (
            host.replace("127.0.0.1", "localhost") + "/2",
            "start it with https://",
        ),
        ("ftp://x/".to_owned(), "open in another app"),
        ("http://".to_owned(), "invalid URL"),
        (format!("{base}/empty"), "opened no page"),
    ] {
        let failed = at_once(&server, "browser_navigate", json!({ "url": url })).await?;
        assert_eq!(failed.is_error, Some(true), "{url:?}: {failed:?}");
        assert!(text_content(&failed).contains(why), "{url:?}: {failed:?}");

        for page in ["1", "2"] {
            let url = format!("{base}/{page}");
            let opened = at_once(&server, "browser_navigate", json!({ "url": url })).await?;
            assert_ne!(opened.is_error, Some(true), "{opened:?}");
            let heading = at_once(&server, "browser_get_html", json!({"selector": "h1"})).await?;
            assert_eq!(text_content(&heading), format!("<h1>Page {page}</h1>"));
        }
    }
    Ok(())
}

/// Chrome's prompt for such a link would swallow every later click on the site.
#[tokio::test]
async fn clicks_still_land_after_a_link_to_another_app_was_refused() -> anyhow::Result<()> {
    let page = "data:text/html,<button onclick=\"this.textContent='hit'\">Go</button>";
    let server = BrowserUseMcpServer::new();
    at_once(&server, "browser_navigate", json!({ "url": page })).await?;
    let code = json!({"code": "for f in (goto_url, new_tab):\n    try: f('ftp://x/')\n    except RuntimeError as e: print(e)"});
    for (tool, arguments) in [
        ("browser_navigate", json!({"url": "ftp://x/"})),
        ("browser_exec", code),
    ] {
        let refused = at_once(&server, tool, arguments).await?;
        let refused = text_content(&refused);
        let times = if tool == "browser_exec" { 2 } else { 1 };
        assert_eq!(
            refused.matches("open in another app").count(),
            times,
            "{refused}"
        );
    }
    at_once(&server, "browser_get_state", json!({})).await?;
    at_once(&server, "browser_click", json!({"index": 0})).await?;
    let button = at_once(&server, "browser_get_html", json!({"selector": "button"})).await?;
    assert!(text_content(&button).contains(">hit<"), "{button:?}");
    Ok(())
}

async fn title(server: &BrowserUseMcpServer) -> anyhow::Result<Value> {
    let state = at_once(server, "browser_get_state", json!({})).await?;
    Ok(state.structured_content.expect("state")["title"].clone())
}

#[tokio::test]
async fn going_back_does_not_wait_for_a_load_that_a_cached_page_never_fires() -> anyhow::Result<()>
{
    let (base, server) = two_pages().await?;
    for _ in 0..2 {
        let url = format!("{base}/2");
        at_once(&server, "browser_navigate", json!({ "url": url })).await?;
        assert_eq!(title(&server).await?, "2");
        at_once(&server, "browser_go_back", json!({})).await?;
        assert_eq!(title(&server).await?, "1");
    }
    Ok(())
}

#[tokio::test]
async fn a_move_within_the_page_is_done_at_once_in_both_directions() -> anyhow::Result<()> {
    let (base, server) = two_pages().await?;
    let url = |state: CallToolResult| state.structured_content.expect("state")["url"].clone();
    let part = format!("{base}/1#part");
    at_once(&server, "browser_navigate", json!({ "url": part })).await?;
    let state = at_once(&server, "browser_get_state", json!({})).await?;
    assert_eq!(url(state), json!(part));
    at_once(&server, "browser_go_back", json!({})).await?;
    let state = at_once(&server, "browser_get_state", json!({})).await?;
    assert_eq!(url(state), json!(format!("{base}/1")));
    Ok(())
}

/// The page itself hears nothing of a frame of another site that goes back.
#[tokio::test]
async fn going_back_in_a_frame_is_done_at_once() -> anyhow::Result<()> {
    let (base, server) = two_pages().await?;
    let other_site = base.replace("127.0.0.1", "localhost");
    let code = format!(
        "goto_url('{base}/1'); wait_for_load()
js(\"document.body.innerHTML = '<iframe></iframe>'; document.querySelector('iframe').src = '{other_site}/1'\"); wait(0.5)
js(\"document.querySelector('iframe').src = '{other_site}/2'\"); wait(0.5)
print(bool(iframe_target('/2')))"
    );
    let output = at_once(&server, "browser_exec", json!({ "code": code })).await?;
    assert!(text_content(&output).starts_with("True"), "{output:?}");
    at_once(&server, "browser_go_back", json!({})).await?;
    let code =
        json!({"code": "wait(0.5); print(bool(iframe_target('/1')), page_info()['url'][-2:])"});
    let output = at_once(&server, "browser_exec", code).await?;
    assert!(text_content(&output).starts_with("True /1"), "{output:?}");
    Ok(())
}
