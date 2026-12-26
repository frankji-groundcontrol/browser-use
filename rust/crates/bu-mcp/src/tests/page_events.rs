//! Dialogs, failed loads, odd page text and a lost browser, seen through the MCP tools.

use super::{call, data_url, text_content, BrowserUseMcpServer};
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{timeout, Duration},
};

/// A frozen page used to hold each call for chromiumoxide's 30 s request timeout.
pub(super) async fn quick(
    server: &BrowserUseMcpServer,
    name: &'static str,
    arguments: Value,
) -> anyhow::Result<CallToolResult> {
    timeout(
        Duration::from_secs(8),
        server.call_browser_tool(call(name, arguments)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("{name} hung"))?
    .map_err(Into::into)
}

pub(super) fn all_text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Serves `routes` (path, extra headers, status, body) for as long as the runtime lives. Without a
/// status there is never an answer, and one for `/slow` takes 0.7 s.
pub(super) async fn serve(routes: &'static [(&str, &str, &str, &str)]) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 4096];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&request[..read]).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("/");
                let (_, headers, status, body) = routes
                    .iter()
                    .find(|route| route.0 == path)
                    .unwrap_or(&("", "", "404 Not Found", ""));
                if status.is_empty() {
                    std::future::pending::<()>().await;
                }
                if path == "/slow" {
                    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
                }
                let kind = if path.ends_with(".js") {
                    "javascript"
                } else {
                    "html"
                };
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\n{headers}Content-Type: text/{kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    Ok(base)
}

#[tokio::test]
async fn dialogs_are_accepted_and_reported() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let html = "<title>Dialogs</title><button onclick=\"alert('Hello there'); \
        document.title = 'ok:' + confirm('Sure?') + ':' + prompt('Name?', 'Ada'); \
        setTimeout(() => alert('later'), 700)\">Go</button>";
    quick(&server, "browser_navigate", json!({"url": data_url(html)})).await?;
    let clicked = quick(&server, "browser_click", json!({"index": 0})).await?;
    let text = all_text(&clicked);
    assert_eq!(text_content(&clicked), "Clicked element 0");
    for line in [
        r#"[dialog alert] "Hello there" (accepted)"#,
        r#"[dialog confirm] "Sure?" (accepted)"#,
        r#"[dialog prompt] "Name?" (accepted)"#,
    ] {
        assert!(text.contains(line), "missing {line}: {text}");
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let state = quick(&server, "browser_get_state", json!({}))
        .await?
        .structured_content
        .expect("structured state");
    assert_eq!(state["title"], "ok:true:Ada");
    assert_eq!(
        state["notices"],
        json!([r#"[dialog alert] "later" (accepted)"#])
    );
    let again = quick(&server, "browser_get_state", json!({})).await?;
    assert_eq!(
        again.structured_content.expect("state")["notices"],
        Value::Null,
        "each dialog is reported once"
    );
    Ok(())
}

#[tokio::test]
async fn turning_dialog_acceptance_off_outlives_the_launch() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    server.actor().hold_dialogs(true);
    let html = "<title>Off</title><script>setTimeout(() => alert('held'), 300)</script>";
    // Not through a tool: that would take the dialogs back.
    server.actor().navigate(data_url(html), false).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(server.actor().take_notices().await?, Vec::<String>::new());
    server.actor().hold_dialogs(false);
    let state = quick(&server, "browser_get_state", json!({})).await?;
    assert_eq!(
        state.structured_content.expect("state")["notices"],
        json!([r#"[dialog alert] "held" (accepted)"#])
    );
    Ok(())
}

#[tokio::test]
async fn a_beforeunload_prompt_does_not_hold_a_navigation() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let html = "<title>Unsaved</title><button>Edit</button>\
        <script>onbeforeunload = event => event.preventDefault()</script>";
    quick(&server, "browser_navigate", json!({"url": data_url(html)})).await?;
    // Chrome only asks on a page the user interacted with.
    quick(&server, "browser_click", json!({"index": 0})).await?;
    let left = quick(
        &server,
        "browser_navigate",
        json!({"url": "data:text/html,<title>Next</title>"}),
    )
    .await?;
    assert_ne!(left.is_error, Some(true), "{left:?}");
    assert!(
        all_text(&left).contains("[dialog beforeunload]"),
        "{left:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_dialog_in_a_popup_does_not_freeze_the_tools() -> anyhow::Result<()> {
    let base = serve(&[
        (
            "/",
            "",
            "200 OK",
            "<title>Opener</title><button onclick=\"window.open('/popup')\">Open</button>",
        ),
        (
            "/popup",
            "",
            "200 OK",
            "<title>Popup</title><script>alert('from popup')</script>",
        ),
    ])
    .await?;
    let server = BrowserUseMcpServer::new();
    quick(&server, "browser_navigate", json!({ "url": base })).await?;
    let clicked = quick(&server, "browser_click", json!({"index": 0})).await?;
    let state = quick(&server, "browser_get_state", json!({})).await?;
    let text = all_text(&clicked) + &all_text(&state);
    assert!(text.contains("from popup"), "{text}");
    Ok(())
}

#[tokio::test]
async fn a_failed_load_behind_a_click_names_the_network_error() -> anyhow::Result<()> {
    let base = serve(&[
        (
            "/",
            "",
            "200 OK",
            "<title>Links</title><a href=/private>Private</a>",
        ),
        (
            "/private",
            "WWW-Authenticate: Basic realm=x\r\n",
            "401 Unauthorized",
            "",
        ),
    ])
    .await?;
    let server = BrowserUseMcpServer::new();
    quick(&server, "browser_navigate", json!({ "url": base })).await?;
    quick(&server, "browser_click", json!({"index": 0})).await?;
    let state = quick(&server, "browser_get_state", json!({}))
        .await?
        .structured_content
        .expect("structured state");
    assert_eq!(
        state["load_error"], "the page did not load: net::ERR_INVALID_AUTH_CREDENTIALS",
        "{state}"
    );
    quick(&server, "browser_navigate", json!({ "url": base })).await?;
    let state = quick(&server, "browser_get_state", json!({})).await?;
    assert_eq!(
        state.structured_content.expect("state")["load_error"],
        Value::Null
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_navigation_names_the_cause() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let failed = quick(
        &server,
        "browser_navigate",
        json!({"url": "http://127.0.0.1:1/"}),
    )
    .await?;
    assert_eq!(failed.is_error, Some(true));
    assert!(text_content(&failed).contains("net::ERR_"), "{failed:?}");
    Ok(())
}

#[tokio::test]
async fn half_an_emoji_in_the_page_does_not_break_reading_it() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let html = r"<title>Cut</title><button id=b>x</button>
        <script>b.textContent = 'Tweet text \ud83d'; b.title = '\u{1f600} ok'</script>";
    quick(&server, "browser_navigate", json!({"url": data_url(html)})).await?;
    let state = quick(&server, "browser_get_state", json!({}))
        .await?
        .structured_content
        .expect("structured state");
    assert_eq!(
        state["interactive_elements"][0]["text"], "\u{1f600} ok",
        "a whole emoji is untouched: {state}"
    );
    let html = quick(&server, "browser_get_html", json!({"selector": "#b"})).await?;
    assert!(
        text_content(&html).contains("Tweet text \u{fffd}"),
        "{html:?}"
    );
    Ok(())
}

/// A cell that was told of a dialog may answer it in the next cell; nobody answers for it meanwhile.
#[tokio::test]
async fn a_cells_dialog_waits_for_its_answer_until_another_tool_drives() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let html = "<title>-</title><script>function ask() { document.title = 'answer:' + confirm('Delete?') }</script>";
    quick(&server, "browser_navigate", json!({"url": data_url(html)})).await?;
    let cell = |code: &'static str| quick(&server, "browser_exec", json!({ "code": code }));

    let asked = cell("js('ask()')").await?;
    assert_eq!(asked.is_error, Some(true));
    assert!(text_content(&asked).contains("A JavaScript confirm is open ('Delete?')"));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let refused =
        cell("_ = cdp('Page.handleJavaScriptDialog', accept=False)\nprint(js('document.title'))")
            .await?;
    assert_eq!(text_content(&refused), "answer:false\n");

    cell("js('ask()')").await?;
    let state = quick(&server, "browser_get_state", json!({})).await?;
    let state = state.structured_content.expect("structured state");
    assert_eq!(state["title"], "answer:true");
    assert_eq!(
        state["notices"],
        json!([r#"[dialog confirm] "Delete?" (accepted)"#])
    );
    Ok(())
}

/// The click's reply waits for its notices behind the next command, and gives up on them after 2 s.
#[tokio::test]
async fn a_notice_nobody_waited_for_is_in_the_next_reply() -> anyhow::Result<()> {
    let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = slow.local_addr()?;
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((mut stream, _)) = slow.accept().await {
            let mut request = [0; 1024];
            let read = stream.read(&mut request).await.unwrap_or(0);
            // The page comes at once, its image never does.
            if request[..read].starts_with(b"GET / ") {
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 14\r\nConnection: close\r\n\r\n<img src=/img>")
                    .await;
            } else {
                open.push(stream);
            }
        }
    });
    let server = BrowserUseMcpServer::new();
    let html = "<title>Ask</title><button onclick=\"confirm('Delete?')\">Go</button>";
    quick(&server, "browser_navigate", json!({"url": data_url(html)})).await?;
    let navigate = async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let slow = json!({"url": format!("http://{address}/")});
        server
            .call_browser_tool(call("browser_navigate", slow))
            .await
    };
    let (clicked, navigated) = tokio::join!(
        quick(&server, "browser_click", json!({"index": 0})),
        navigate
    );
    let state = quick(&server, "browser_get_state", json!({})).await?;
    let all = [all_text(&clicked?), all_text(&navigated?), all_text(&state)].join("\n");
    assert_eq!(
        all.matches("[dialog confirm]").count(),
        1,
        "reported once: {all}"
    );
    Ok(())
}
