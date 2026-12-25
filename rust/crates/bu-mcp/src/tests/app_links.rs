//! Pages that want to open another app. `ftp:` raises Chrome's prompt; `mailto:` would start the mail
//! app of whoever runs these tests.

use super::{
    page_events::{all_text, quick, serve},
    text_content, BrowserUseMcpServer,
};
use rmcp::model::CallToolResult;
use serde_json::{json, Value};
use tokio::time::Duration;

const STOPPED: &str =
    "[The page tried to open ftp://nobody.invalid/ in another app; browser-use stopped it]";

const REDIRECT: (&str, &str, &str, &str) = (
    "/away",
    "Location: ftp://nobody.invalid/\r\n",
    "302 Found",
    "",
);

async fn index(server: &BrowserUseMcpServer, index: usize) -> anyhow::Result<CallToolResult> {
    quick(server, "browser_click", json!({ "index": index })).await
}

async fn state(server: &BrowserUseMcpServer) -> anyhow::Result<Value> {
    let state = quick(server, "browser_get_state", json!({})).await?;
    Ok(state.structured_content.expect("structured state"))
}

/// The state once a link was reported in it or in `said`, and all that was said by then. Chrome
/// needs a new process for an error page, which takes a busy machine a while.
async fn reported(
    server: &BrowserUseMcpServer,
    mut said: String,
) -> anyhow::Result<(Value, String)> {
    for _ in 0..40 {
        let state = state(server).await?;
        said += &state["notices"].to_string();
        if said.contains(STOPPED) {
            return Ok((state, said));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!("no word of the link: {said}")
}

#[tokio::test]
async fn a_page_that_wants_another_app_stays_usable_and_is_reported() -> anyhow::Result<()> {
    macro_rules! page {
        ($path:literal, $rest:literal) => {
            (
                $path,
                "",
                "200 OK",
                concat!(
                    "<title>-</title><button onclick=\"document.title='hit'\">Check</button>",
                    $rest
                ),
            )
        };
    }
    let base = serve(&[
        page!("/link", "<a href='ftp://nobody.invalid/'>Go</a>"),
        page!("/script", "<button onclick=\"location.href='ftp://nobody.invalid/'\">Go</button>"),
        page!("/form", "<form action='ftp://nobody.invalid/' method=post><button>Go</button></form>"),
        page!("/frame", "<button onclick=\"const f=document.createElement('iframe');f.src='ftp://nobody.invalid/';document.body.append(f)\">Go</button>"),
        page!("/tab", "<a href='ftp://nobody.invalid/' target=_blank>Go</a>"),
        page!("/window", "<button onclick=\"window.open('ftp://nobody.invalid/')\">Go</button>"),
        page!("/popup", "<button onclick=\"window.open('/loads')\">Go</button>"),
        ("/loads", "", "200 OK", "<title>popup</title><script>location.href='ftp://nobody.invalid/'</script>"),
    ])
    .await?;
    let server = BrowserUseMcpServer::new();
    for path in [
        "/link", "/script", "/form", "/frame", "/tab", "/window", "/popup",
    ] {
        let url = format!("{base}{path}");
        quick(&server, "browser_navigate", json!({ "url": url })).await?;
        let went = all_text(&index(&server, 1).await?);
        let checked = all_text(&index(&server, 0).await?);
        let (state, said) = reported(&server, went + &checked).await?;
        assert_eq!(said.matches(STOPPED).count(), 1, "{path}: {said}");
        assert_eq!(state["title"], "hit", "{path}: {state}");
        assert_eq!(state["url"], url);
        if path == "/popup" {
            let tabs = state["tabs"].as_array().expect("tabs");
            assert!(
                tabs.iter().any(|tab| tab["title"] == "popup"),
                "it stays as well: {tabs:?}"
            );
        }
    }
    server.actor().shutdown().await?;
    Ok(())
}

/// Chrome's own words for it blame an administrator.
#[tokio::test]
async fn a_redirect_to_another_app_says_what_it_was() -> anyhow::Result<()> {
    let base = serve(&[
        (
            "/",
            "",
            "200 OK",
            "<title>-</title><button onclick=\"document.title='hit'\">Check</button><a href=/away>Go</a>",
        ),
        REDIRECT,
    ])
    .await?;
    let server = BrowserUseMcpServer::new();
    quick(&server, "browser_navigate", json!({ "url": base })).await?;
    let clicked = all_text(&index(&server, 1).await?);
    let (_, said) = reported(&server, clicked).await?;
    assert_eq!(said.matches(STOPPED).count(), 1, "{said}");
    let why =
        "it leads to ftp://nobody.invalid/, which opens in another app; browser-use stopped it";
    let shown = state(&server).await?;
    assert_eq!(
        shown["load_error"],
        format!("the page did not load: {why}"),
        "{shown}"
    );
    quick(&server, "browser_go_back", json!({})).await?;
    index(&server, 0).await?;
    assert_eq!(state(&server).await?["title"], "hit");

    let away = format!("{base}/away");
    let refused = quick(&server, "browser_navigate", json!({ "url": away })).await?;
    assert_eq!(refused.is_error, Some(true));
    let refused = text_content(&refused).to_owned();
    assert!(
        refused.ends_with(&format!("failed to navigate to {away}: {why}")),
        "{refused}"
    );

    let code = format!("print(goto_url({away:?})['errorText'])");
    let cell = all_text(&quick(&server, "browser_exec", json!({ "code": code })).await?);
    assert!(cell.starts_with(&format!("{why}\n")), "{cell}");
    assert_eq!(cell.matches(STOPPED).count(), 1, "{cell}");
    server.actor().shutdown().await?;
    Ok(())
}

/// Frames of other sites have a DevTools session of their own, also inside one another.
#[tokio::test]
async fn a_frame_of_another_site_keeps_its_page_when_it_wants_another_app() -> anyhow::Result<()> {
    let base = serve(&[
        (
            "/",
            "",
            "200 OK",
            "<title>-</title><script>onmessage = event => document.title = event.data; \
             document.write(`<iframe src='http://localhost:${location.port}/middle' style='position:fixed;left:0;top:0;border:0'></iframe>`)</script>",
        ),
        (
            "/middle",
            "",
            "200 OK",
            "<body style='margin:0'><script>document.write(`<iframe src='http://127.0.0.1:${location.port}/inner' style='border:0'></iframe>`)</script>",
        ),
        (
            "/inner",
            "",
            "200 OK",
            "<body style='margin:0;font:20px/20px monospace'><a href='ftp://nobody.invalid/' style='display:block'>Go</a>\
             <div onclick=\"top.postMessage('hit', '*')\">Check</div><a href=/away>Away</a>",
        ),
        REDIRECT,
    ])
    .await?;
    let server = BrowserUseMcpServer::new();
    quick(&server, "browser_navigate", json!({ "url": base })).await?;
    let click = |y: u32| {
        quick(
            &server,
            "browser_click",
            json!({"coordinate_x": 10, "coordinate_y": y}),
        )
    };
    // Chrome learns a little after the load event where on the page a frame inside a frame is.
    let mut said = String::new();
    for _ in 0..10 {
        said += &all_text(&click(10).await?);
        if said.contains(STOPPED) {
            break;
        }
    }
    assert_eq!(said.matches(STOPPED).count(), 1, "{said}");
    click(30).await?;
    assert_eq!(state(&server).await?["title"], "hit");
    // A redirect takes the frame, but nothing else.
    let gone = all_text(&click(50).await?);
    let (_, said) = reported(&server, gone).await?;
    assert_eq!(said.matches(STOPPED).count(), 1, "{said}");
    server.actor().shutdown().await?;
    Ok(())
}

/// Somebody else's browser: we may not stop the link, and Chrome's prompt takes the tab's input.
#[tokio::test]
async fn a_click_that_chromes_prompt_swallows_is_an_error() -> anyhow::Result<()> {
    let base = serve(&[
        (
            "/",
            "",
            "200 OK",
            "<title>-</title><button onclick=\"document.title='hit'\">Check</button><a href=/away>Go</a><input>",
        ),
        REDIRECT,
    ])
    .await?;
    let profile = std::env::temp_dir().join(format!("bu-app-links-{}", std::process::id()));
    std::env::set_var("BROWSER_USE_USER_DATA_DIR", &profile);
    let owner = BrowserUseMcpServer::new();
    let address = owner.actor().debug_target(true).await;
    std::env::remove_var("BROWSER_USE_USER_DATA_DIR");
    std::env::set_var("BROWSER_USE_CDP_URL", address?.websocket_url);
    let guest = BrowserUseMcpServer::new();
    let attached = guest.actor().debug_target(true).await;
    std::env::remove_var("BROWSER_USE_CDP_URL");
    attached?;

    // On a profile that is not ours to change the redirect gets through as well.
    for server in [&owner, &guest] {
        quick(server, "browser_navigate", json!({ "url": base })).await?;
        let clicked = index(server, 1).await?;
        assert_ne!(clicked.is_error, Some(true));
        let said = all_text(&clicked);
        assert!(
            said.contains("[The page asked Chrome to open ftp://nobody.invalid/ in another app."),
            "{said}"
        );
        let key = json!({"key": "Enter"});
        let point = json!({"coordinate_x": 5, "coordinate_y": 5, "text": "x"});
        for (tool, arguments) in [
            ("browser_click", json!({"index": 0})),
            (
                "browser_click",
                json!({"coordinate_x": 20, "coordinate_y": 20}),
            ),
            ("browser_press_key", key),
            ("browser_type", point.clone()),
            ("browser_paste_at_coordinates", point),
        ] {
            let lost = quick(server, tool, arguments).await?;
            assert_eq!(lost.is_error, Some(true), "{tool}: {lost:?}");
            let lost = text_content(&lost);
            for part in [
                "Chrome shows a prompt for ftp://nobody.invalid/",
                "The user can answer it in the browser",
                "opening another site",
            ] {
                assert!(lost.contains(part), "{tool}: {lost}");
            }
        }
        // Text for a field does not come from the keyboard, so it arrives.
        let typed = quick(server, "browser_type", json!({"index": 2, "text": "typed"})).await?;
        assert_ne!(typed.is_error, Some(true), "{typed:?}");

        let other = base.replace("127.0.0.1", "localhost");
        quick(server, "browser_navigate", json!({ "url": other })).await?;
        let landed = index(server, 0).await?;
        assert_ne!(landed.is_error, Some(true), "{landed:?}");
        assert_eq!(state(server).await?["title"], "hit");
    }
    guest.actor().shutdown().await?;
    owner.actor().shutdown().await?;
    std::fs::remove_dir_all(profile)?;
    Ok(())
}
