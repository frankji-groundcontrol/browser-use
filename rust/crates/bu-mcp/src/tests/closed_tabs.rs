//! The current tab goes away without a command that closes it, as sign-in windows do.

use super::{
    navigation::with_browser,
    page_events::{all_text, quick, serve},
    text_content, BrowserUseMcpServer,
};
use rmcp::model::CallToolResult;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{sleep, Duration},
};

/// Two tabs: the current one can open a sign-in window, the other one has nothing to do with it.
async fn home() -> anyhow::Result<(String, BrowserUseMcpServer)> {
    let base = serve(&[
        ("/", "", "200 OK", "<title>Home</title><button onclick=\"window.open('/signin')\">Sign in</button><p style='height:5000px'>text"),
        ("/signin", "", "200 OK", "<title>Sign in</title><button onclick='window.close()'>Allow</button>"),
        ("/other", "", "200 OK", "<title>Other</title>"),
        ("/empty", "", "204 No Content", ""),
        ("/silent", "", "", ""),
        ("/closes", "", "200 OK", "<img src=/silent><script>window.close()</script>"),
        ("/code", "", "200 OK", "<title>Code</title><input type=password oninput='value.length < 6 || window.close()' style='position:fixed;left:0;top:0;width:200px;height:50px'>"),
    ])
    .await?;
    let server = with_browser().await?;
    let other = format!("{base}/other");
    quick(&server, "browser_navigate", json!({ "url": other })).await?;
    let new_tab = json!({ "url": base, "new_tab": true });
    quick(&server, "browser_navigate", new_tab).await?;
    Ok((base, server))
}

async fn tabs(server: &BrowserUseMcpServer) -> anyhow::Result<Vec<Value>> {
    let tabs = quick(server, "browser_list_tabs", json!({})).await?;
    Ok(serde_json::from_str(text_content(&tabs))?)
}

/// Opens the sign-in window from the current tab and goes there. Its id and that of its opener.
async fn sign_in(server: &BrowserUseMcpServer) -> anyhow::Result<[String; 2]> {
    let state = quick(server, "browser_get_state", json!({})).await?;
    assert!(text_content(&state).contains("Home"), "{state:?}");
    quick(server, "browser_click", json!({"index": 0})).await?;
    for _ in 0..40 {
        let tabs = tabs(server).await?;
        let id = |tab: &Value| tab["id"].as_str().unwrap().to_owned();
        if let Some(popup) = tabs.iter().find(|tab| tab["title"] == "Sign in") {
            let opener = tabs.iter().find(|tab| tab["active"] == true).map(id);
            quick(server, "browser_switch_tab", json!({"tab_id": id(popup)})).await?;
            return Ok([id(popup), opener.unwrap()]);
        }
        sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!("no sign-in window opened")
}

/// The current tab closes by itself. Returns once it has, as Chrome's own list of tabs says: a tool
/// would find out and tell.
async fn closes_itself(server: &BrowserUseMcpServer) -> anyhow::Result<()> {
    let browser = server.actor().debug_target(false).await?;
    let tab = browser.target_id.expect("a current tab");
    let host = browser.websocket_url.split('/').nth(2).expect("a host");
    let close = "setTimeout(() => window.close(), 0); true";
    server.actor().evaluate(close).await?;
    for _ in 0..200 {
        let mut chrome = tokio::net::TcpStream::connect(host).await?;
        let ask = format!("GET /json/list HTTP/1.1\r\nHost: {host}\r\n\r\n");
        chrome.write_all(ask.as_bytes()).await?;
        let mut tabs = Vec::new();
        while !tabs.trim_ascii_end().ends_with(b"]") {
            anyhow::ensure!(chrome.read_buf(&mut tabs).await? > 0, "no list of tabs");
        }
        if !String::from_utf8_lossy(&tabs).contains(&tab) {
            return Ok(());
        }
        sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("the tab stays open")
}

/// The sign-in window opened and is done. Returns the line that tells of it.
async fn signed_in(server: &BrowserUseMcpServer) -> anyhow::Result<String> {
    let [popup, opener] = sign_in(server).await?;
    closes_itself(server).await?;
    Ok(format!(
        "tab {popup}, which was the current one, has closed; tab {opener} is the current one now"
    ))
}

fn works(result: &CallToolResult, line: &str, name: &str) {
    assert_ne!(result.is_error, Some(true), "{name}: {result:?}");
    let text = all_text(result);
    assert_eq!(text.matches(line).count(), 1, "{name}: {line}: {text}");
}

#[tokio::test]
async fn tools_go_on_in_the_opener_when_the_current_tab_closed_and_say_so_once(
) -> anyhow::Result<()> {
    let (base, server) = home().await?;
    for (name, arguments) in [
        ("browser_get_state", json!({})),
        ("browser_scroll", json!({"direction": "down"})),
        ("browser_get_html", json!({"selector": "button"})),
        ("browser_list_tabs", json!({})),
        ("browser_navigate", json!({ "url": base })),
    ] {
        let line = signed_in(&server).await?;
        works(&quick(&server, name, arguments).await?, &line, name);
        let state = quick(&server, "browser_get_state", json!({})).await?;
        assert!(
            !all_text(&state).contains("has closed"),
            "{name}: {state:?}"
        );
        let state = state.structured_content.unwrap();
        assert_eq!(state["title"], "Home", "{name}");
        assert_eq!(state["tabs"].as_array().unwrap().len(), 2, "{name}");
    }

    // A new tab takes over instead, unless it is refused.
    let line = signed_in(&server).await?;
    let empty = json!({"url": format!("{base}/empty"), "new_tab": true});
    let refused = quick(&server, "browser_navigate", empty).await?;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    assert_eq!(all_text(&refused).matches(&line).count(), 1, "{refused:?}");
    let state = quick(&server, "browser_get_state", json!({})).await?;
    assert!(!all_text(&state).contains("has closed"), "{state:?}");
    assert_eq!(state.structured_content.unwrap()["title"], "Home");
    server.actor().shutdown().await?;
    Ok(())
}

/// The model means the page that is gone, and the next one can have a button in the same place.
#[tokio::test]
async fn input_meant_for_a_tab_that_closed_goes_nowhere() -> anyhow::Result<()> {
    let (_, server) = home().await?;
    for (name, arguments) in [
        ("browser_click", json!({"index": 0})),
        (
            "browser_click",
            json!({"coordinate_x": 20, "coordinate_y": 20}),
        ),
        ("browser_press_key", json!({"key": "Tab"})),
        ("browser_type", json!({"index": 0, "text": "x"})),
        ("browser_go_back", json!({})),
    ] {
        let line = signed_in(&server).await?;
        let refused = quick(&server, name, arguments).await?;
        assert_eq!(refused.is_error, Some(true), "{name}: {refused:?}");
        let text = all_text(&refused);
        assert!(
            text.contains(&format!("nothing was sent: {line}")),
            "{name}: {text}"
        );
        let state = quick(&server, "browser_get_state", json!({})).await?;
        assert!(
            !all_text(&state).contains("has closed"),
            "{name}: {state:?}"
        );
        let state = state.structured_content.unwrap();
        assert_eq!(state["title"], "Home", "{name}");
        assert_eq!(state["tabs"].as_array().unwrap().len(), 2, "{name}");
    }
    server.actor().shutdown().await?;
    Ok(())
}

/// A command under way when its tab closes gets no answer from Chrome: it took 30 s to fail.
#[tokio::test]
async fn a_tab_that_closes_under_a_command_ends_it_at_once() -> anyhow::Result<()> {
    let (_, server) = home().await?;
    for by_index in [true, false] {
        let [popup, opener] = sign_in(&server).await?;
        quick(&server, "browser_get_state", json!({})).await?;
        let at = match by_index {
            true => json!({"index": 0}),
            false => json!({"coordinate_x": 20, "coordinate_y": 20}),
        };
        // The button closes the window.
        let clicked = quick(&server, "browser_click", at).await?;
        assert_ne!(clicked.is_error, Some(true), "{clicked:?}");
        let line = format!("tab {popup}, which was the current one, has closed; tab {opener} is the current one now");
        assert_eq!(all_text(&clicked).matches(&line).count(), 1, "{clicked:?}");
    }

    sign_in(&server).await?;
    let waits = "setTimeout(() => window.close(), 300); new Promise(() => {})";
    let actor = server.actor();
    let ended = tokio::time::timeout(Duration::from_secs(5), actor.evaluate(waits));
    let error = ended.await?.unwrap_err();
    assert_eq!(error.root_cause().to_string(), "the tab has closed");

    sign_in(&server).await?;
    let close = "setTimeout(() => window.close(), 300); true";
    server.actor().evaluate(close).await?;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/", silent.local_addr()?);
    let ended = quick(&server, "browser_navigate", json!({ "url": url })).await?;
    let text = all_text(&ended);
    assert!(text.contains(": the tab has closed\n[tab "), "{text}");
    server.actor().shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_tab_that_closes_during_a_cell_is_told_to_the_next_tool() -> anyhow::Result<()> {
    let (_, server) = home().await?;
    let [popup, opener] = sign_in(&server).await?;
    let code = "js('setTimeout(() => window.close(), 0)')\nwhile any(t['title'] == 'Sign in' for t in list_tabs()): wait(0.1)";
    quick(&server, "browser_exec", json!({ "code": code })).await?;
    let scrolled = quick(&server, "browser_scroll", json!({"direction": "down"})).await?;
    let line = format!(
        "tab {popup}, which was the current one, has closed; tab {opener} is the current one now"
    );
    works(&scrolled, &line, "browser_scroll");

    // A cell that comes first is told itself, and never goes on in another tab.
    let [popup, _] = sign_in(&server).await?;
    closes_itself(&server).await?;
    let title = json!({"code": "print(js('document.title'))"});
    let told = all_text(&quick(&server, "browser_exec", title).await?);
    assert!(
        told.contains("tab-closed: your tab ") && told.contains(&popup),
        "{told}"
    );
    server.actor().shutdown().await?;
    Ok(())
}

/// It took 8 s and was a success.
#[tokio::test]
async fn a_back_to_a_page_that_closes_its_tab_is_an_error_at_once() -> anyhow::Result<()> {
    let (base, server) = home().await?;
    let [popup, opener] = sign_in(&server).await?;
    // A page with a popup is not kept in the back/forward cache.
    let script = "window.open(); history.replaceState(0, '', '/closes'); true";
    server.actor().evaluate(script).await?;
    let other = json!({ "url": format!("{base}/other") });
    quick(&server, "browser_navigate", other).await?;
    let back = quick(&server, "browser_go_back", json!({})).await?;
    assert_eq!(back.is_error, Some(true), "{back:?}");
    let text = all_text(&back);
    assert!(text.contains("/closes: the tab has closed"), "{text}");
    let line = format!(
        "tab {popup}, which was the current one, has closed; tab {opener} is the current one now"
    );
    assert_eq!(text.matches(&line).count(), 1, "{text}");
    server.actor().shutdown().await?;
    Ok(())
}

/// As the last digit of a one-time code does.
#[tokio::test]
async fn text_that_makes_the_page_close_its_tab_has_arrived_and_is_off_the_clipboard(
) -> anyhow::Result<()> {
    let (base, server) = home().await?;
    let copy = "cdp('Runtime.evaluate', userGesture=True, expression=\"addEventListener('copy', e => { e.preventDefault(); e.clipboardData.setData('text/plain', 'before') }, { once: true }); document.execCommand('copy')\")";
    quick(&server, "browser_exec", json!({ "code": copy })).await?;
    for name in ["browser_paste_at_coordinates", "browser_type"] {
        let [popup, opener] = sign_in(&server).await?;
        let code = json!({ "url": format!("{base}/code") });
        quick(&server, "browser_navigate", code).await?;
        let arguments = json!({"coordinate_x": 20, "coordinate_y": 20, "text": "s3cret"});
        let typed = quick(&server, name, arguments).await?;
        let line = format!("tab {popup}, which was the current one, has closed; tab {opener} is the current one now");
        works(&typed, &line, name);
        assert!(!all_text(&typed).contains("s3cret"), "{name}: {typed:?}");
        let clipboard = quick(&server, "browser_read_clipboard", json!({})).await?;
        assert!(
            all_text(&clipboard).contains("before"),
            "{name}: {clipboard:?}"
        );
        assert_eq!(tabs(&server).await?.len(), 2, "{name}");
    }
    server.actor().shutdown().await?;
    Ok(())
}

/// The next reply named a tab that had closed long before.
#[tokio::test]
async fn a_tab_that_closed_during_a_cell_is_not_told_of_after_another_was_chosen(
) -> anyhow::Result<()> {
    for by_cell in [true, false] {
        let (_, server) = home().await?;
        let [_, opener] = sign_in(&server).await?;
        let mut code = "js('setTimeout(() => window.close(), 0)')\nwhile any(t['title'] == 'Sign in' for t in list_tabs()): wait(0.1)".to_owned();
        if by_cell {
            code += "\n_ = switch_tab(next(t for t in list_tabs() if t['title'] == 'Home'))";
        }
        quick(&server, "browser_exec", json!({ "code": code })).await?;
        if !by_cell {
            quick(&server, "browser_switch_tab", json!({ "tab_id": opener })).await?;
        }
        let other = tabs(&server).await?;
        let other = other.iter().find(|tab| tab["title"] == "Other").unwrap();
        for tab in [other["id"].as_str().unwrap(), &opener] {
            quick(&server, "browser_close_tab", json!({ "tab_id": tab })).await?;
        }
        let sessions = quick(&server, "browser_list_sessions", json!({})).await?;
        assert_eq!(all_text(&sessions), "No active browser sessions");
        server.actor().shutdown().await?;
    }
    Ok(())
}
