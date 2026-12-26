//! Navigating to what is no page, and going back, through the MCP tools.

use super::{call, page_events::serve, text_content, BrowserUseMcpServer};
use bu_actor::BrowserUrlPolicy;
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

/// A server whose browser is up already: a loaded machine starts one slower than the calls timed here.
pub(super) async fn with_browser() -> anyhow::Result<BrowserUseMcpServer> {
    let server = BrowserUseMcpServer::new();
    server.actor().debug_target(true).await?;
    Ok(server)
}

async fn two_pages() -> anyhow::Result<(String, BrowserUseMcpServer)> {
    let base = serve(&[
        ("/1", "", "200 OK", "<title>1</title><h1>Page 1</h1>"),
        ("/2", "", "200 OK", "<title>2</title><h1>Page 2</h1>"),
        ("/empty", "", "204 No Content", ""),
    ])
    .await?;
    let server = with_browser().await?;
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
    let server = with_browser().await?;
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

/// A server with `/first`, whose entry in the history leads to `path` once the tab has moved on, to
/// `/2` in the same tab.
async fn moved_on_from(path: &str) -> anyhow::Result<(String, BrowserUseMcpServer)> {
    let base = serve(&[
        ("/first", "", "200 OK", "<title>first</title>"),
        ("/2", "", "200 OK", "<title>2</title>"),
        ("/other", "", "200 OK", "<title>other</title>"),
        ("/empty", "", "204 No Content", ""),
        (
            "/file",
            "Content-Disposition: attachment\r\n",
            "200 OK",
            "x",
        ),
        ("/dead", "", "500 Internal Server Error", ""),
        ("/silent", "", "", ""),
        (
            "/loading",
            "",
            "200 OK",
            "<title>loading</title><img src=/silent>",
        ),
    ])
    .await?;
    let server = with_browser().await?;
    let first = format!("{base}/first");
    at_once(&server, "browser_navigate", json!({ "url": first })).await?;
    // A page with a popup is not kept in the back/forward cache.
    let script = format!("window.open(); history.replaceState(0, '', '{path}'); true");
    server.actor().evaluate(&script).await?;
    let second = format!("{base}/2");
    at_once(&server, "browser_navigate", json!({ "url": second })).await?;
    Ok((base, server))
}

#[tokio::test]
async fn a_back_that_opens_no_page_is_an_error_at_once() -> anyhow::Result<()> {
    for (path, why) in [
        ("/empty", "/empty opened no page (net::ERR_ABORTED: "),
        ("/file", "/file opened no page (net::ERR_ABORTED: "),
        ("/dead", "/dead: net::ERR_HTTP_RESPONSE_CODE_FAILURE"),
    ] {
        let (_, server) = moved_on_from(path).await?;
        let back = at_once(&server, "browser_go_back", json!({})).await?;
        assert_eq!(back.is_error, Some(true), "{path}: {back:?}");
        assert!(text_content(&back).contains(why), "{path}: {back:?}");
        // Chrome puts a page of its own in the place of a dead one.
        let kept = title(&server).await? == "2";
        assert_eq!(kept, path != "/dead", "{path}");
    }

    // Nor is there one before the first page of a tab.
    let server = with_browser().await?;
    let back = at_once(&server, "browser_go_back", json!({})).await?;
    assert_eq!(back.is_error, Some(true), "{back:?}");
    assert!(text_content(&back).contains("no earlier page"), "{back:?}");
    Ok(())
}

/// These took 5 s, and the first left a page that no tool could read for 30 s.
#[tokio::test]
async fn a_back_to_a_slow_server_has_the_budgets_of_a_navigation() -> anyhow::Result<()> {
    let silent = async {
        let (_, server) = moved_on_from("/silent").await?;
        let back = server
            .call_browser_tool(call("browser_go_back", json!({})))
            .await?;
        assert_eq!(back.is_error, Some(true), "{back:?}");
        let why = "/silent sent no page within 20s; the tab still shows the one it had";
        assert!(text_content(&back).contains(why), "{back:?}");
        assert_eq!(title(&server).await?, "2");
        anyhow::Ok(())
    };
    let loading = async {
        let (_, server) = moved_on_from("/loading").await?;
        let back = server
            .call_browser_tool(call("browser_go_back", json!({})))
            .await?;
        assert_ne!(back.is_error, Some(true), "{back:?}");
        let note = "Navigated back (note: page did not finish loading within 8s; ";
        assert!(text_content(&back).starts_with(note), "{back:?}");
        assert_eq!(title(&server).await?, "loading");
        anyhow::Ok(())
    };
    tokio::try_join!(silent, loading)?;
    Ok(())
}

/// The page is gone before it can say that it went.
#[tokio::test]
async fn going_back_to_the_blank_start_of_a_new_tab_works() -> anyhow::Result<()> {
    let (base, server) = two_pages().await?;
    for _ in 0..5 {
        let url = format!("{base}/2");
        let new_tab = json!({"url": url, "new_tab": true});
        at_once(&server, "browser_navigate", new_tab).await?;
        let back = at_once(&server, "browser_go_back", json!({})).await?;
        assert_eq!(text_content(&back), "Navigated back");
        let state = at_once(&server, "browser_get_state", json!({})).await?;
        let state = state.structured_content.expect("state");
        assert_eq!(state["url"], "about:blank");
    }
    Ok(())
}

/// Only Chrome's history tells that a frame went back. Its entries have one URL, as these do.
#[tokio::test]
async fn a_back_between_two_documents_with_one_url_waits_for_the_page() -> anyhow::Result<()> {
    for path in ["/other", "/empty"] {
        let (_, server) = moved_on_from(path).await?;
        let rename = format!("history.replaceState(0, '', '{path}'); true");
        server.actor().evaluate(&rename).await?;
        let back = at_once(&server, "browser_go_back", json!({})).await?;
        let (said, shown) = match path {
            "/other" => ("Navigated back", "other"),
            _ => ("opened no page", "2"),
        };
        assert!(text_content(&back).contains(said), "{back:?}");
        assert_eq!(title(&server).await?, shown);
    }
    Ok(())
}

fn loopback_only() -> BrowserUrlPolicy {
    BrowserUrlPolicy {
        allowed_domains: vec!["127.0.0.1".into()],
        ..Default::default()
    }
}

/// A tab that waits for the next page runs no script, so nobody can ask it what it shows.
#[tokio::test]
async fn going_back_works_while_a_link_waits_for_a_silent_server() -> anyhow::Result<()> {
    let base = serve(&[
        ("/", "", "200 OK", "<title>start</title>"),
        (
            "/link",
            "",
            "200 OK",
            "<title>link</title><a href=/silent>x</a>",
        ),
        ("/silent", "", "", ""),
        ("/empty", "", "204 No Content", ""),
    ])
    .await?;
    for policy in [BrowserUrlPolicy::default(), loopback_only()] {
        let server = with_browser().await?;
        server.actor().set_policy(policy).await?;
        for path in ["/", "/link"] {
            let url = format!("{base}{path}");
            at_once(&server, "browser_navigate", json!({ "url": url })).await?;
        }
        assert_eq!(title(&server).await?, "link");
        at_once(&server, "browser_click", json!({"index": 0})).await?;
        let back = at_once(&server, "browser_go_back", json!({})).await?;
        assert_eq!(text_content(&back), "Navigated back");
        assert_eq!(title(&server).await?, "start");

        // A tab that never got a page has no URL.
        let popup = "js(\"window.open('/empty'); 1\"); wait(0.5); _ = switch_tab(next(t for t in list_tabs() if not t['title']))";
        let opened = call("browser_exec", json!({ "code": popup }));
        let opened = server.call_browser_tool(opened).await?;
        assert_ne!(opened.is_error, Some(true), "{opened:?}");
        let back = at_once(&server, "browser_go_back", json!({})).await?;
        assert!(text_content(&back).contains("no earlier page"), "{back:?}");
    }
    Ok(())
}

/// It stands for the address that failed, not for one of Chrome's own.
#[tokio::test]
async fn the_url_policy_judges_an_error_page_by_the_address_that_failed() -> anyhow::Result<()> {
    let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let allowed = format!("http://{}/gone", gone.local_addr()?);
    drop(gone);
    let forbidden = allowed.replace("127.0.0.1", "localhost");
    let base = serve(&[("/", "", "200 OK", "<title>start</title>")]).await?;
    let server = with_browser().await?;
    // The policy comes after the page: it keeps a tab from asking for a forbidden one.
    let state_at = |url: &str, new_tab: bool| {
        let (server, arguments) = (&server, json!({ "url": url, "new_tab": new_tab }));
        async move {
            let policy = BrowserUrlPolicy::default();
            server.actor().set_policy(policy).await?;
            at_once(server, "browser_navigate", arguments).await?;
            server.actor().set_policy(loopback_only()).await?;
            at_once(server, "browser_get_state", json!({})).await
        }
    };
    state_at(&base, false).await?;
    let state = state_at(&allowed, false).await?;
    assert_ne!(state.is_error, Some(true), "{state:?}");
    assert_eq!(state.structured_content.expect("state")["url"], allowed);
    let back = at_once(&server, "browser_go_back", json!({})).await?;
    assert_eq!(text_content(&back), "Navigated back");

    // Nor is another tab reset for it.
    state_at(&allowed, false).await?;
    let state = state_at(&base, true).await?.structured_content;
    let state = state.expect("state");
    let tabs = state["tabs"].as_array().expect("tabs");
    assert!(tabs.iter().any(|tab| tab["url"] == allowed), "{state}");
    assert_eq!(state["notices"], Value::Null);

    let refused = state_at(&forbidden, false).await?;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    let why = "localhost is not in allowed_domains (127.0.0.1); reset to about:blank";
    assert!(text_content(&refused).contains(why), "{refused:?}");

    // Going back judges it by the history.
    let policy = BrowserUrlPolicy::default();
    server.actor().set_policy(policy).await?;
    let again = json!({ "url": forbidden });
    at_once(&server, "browser_navigate", again).await?;
    server.actor().set_policy(loopback_only()).await?;
    let refused = at_once(&server, "browser_go_back", json!({})).await?;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    assert!(text_content(&refused).contains(why), "{refused:?}");
    Ok(())
}

/// A page that a click asked for is not in the history until it arrives.
#[tokio::test]
async fn going_back_while_the_next_page_is_on_its_way_does_not_skip_one() -> anyhow::Result<()> {
    let base = serve(&[
        ("/list", "", "200 OK", "<title>list</title>"),
        (
            "/form",
            "",
            "200 OK",
            "<title>form</title><a href=/slow>Help</a>",
        ),
        ("/slow", "", "200 OK", "<title>help</title>"),
    ])
    .await?;
    let server = with_browser().await?;
    for path in ["/list", "/form"] {
        let url = format!("{base}{path}");
        at_once(&server, "browser_navigate", json!({ "url": url })).await?;
    }
    at_once(&server, "browser_get_state", json!({})).await?;
    at_once(&server, "browser_click", json!({"index": 0})).await?;
    at_once(&server, "browser_go_back", json!({})).await?;
    assert_eq!(title(&server).await?, "form");
    Ok(())
}

#[tokio::test]
async fn a_tab_whose_server_is_silent_does_not_hold_up_the_others() -> anyhow::Result<()> {
    let base = serve(&[
        (
            "/",
            "",
            "200 OK",
            "<title>start</title><a href=/silent target=_blank>Open</a>",
        ),
        ("/silent", "", "", ""),
    ])
    .await?;
    let server = with_browser().await?;
    at_once(&server, "browser_navigate", json!({ "url": base })).await?;
    at_once(&server, "browser_get_state", json!({})).await?;
    at_once(&server, "browser_click", json!({"index": 0})).await?;
    assert_eq!(title(&server).await?, "start");
    let tabs = at_once(&server, "browser_list_tabs", json!({})).await?;
    let tabs: Vec<Value> = serde_json::from_str(text_content(&tabs))?;
    assert_eq!(tabs.len(), 2, "{tabs:?}");
    Ok(())
}

/// The page stays, complete, but its `load` event never comes.
#[tokio::test]
async fn a_page_whose_script_goes_somewhere_forbidden_has_loaded() -> anyhow::Result<()> {
    let leave = "<title>stays</title>\
        <script>location.href = location.href.replace('127.0.0.1', 'localhost') + 'x'</script>";
    let routes = Box::leak(Box::new([("/", "", "200 OK", leave)]));
    let base = serve(routes).await?;
    let server = with_browser().await?;
    server.actor().set_policy(loopback_only()).await?;
    let opened = at_once(&server, "browser_navigate", json!({ "url": base })).await?;
    assert_ne!(opened.is_error, Some(true), "{opened:?}");
    let told = super::page_events::all_text(&opened);
    assert!(!told.contains("did not finish"), "{told}");
    assert!(told.contains("[blocked: localhost is not in"), "{told}");
    assert_eq!(title(&server).await?, "stays");
    Ok(())
}
