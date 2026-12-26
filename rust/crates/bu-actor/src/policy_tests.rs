use super::*;
use bu_cdp::BrowserLaunchOptions;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// A stall here once sat silent for 10 minutes; a wall-clock bound turns it into a
// failure that names the test (the cause was never reproduced as a true hang).
#[tokio::test]
async fn forbidden_first_page_and_mutations_fail_closed() -> Result<()> {
    tokio::time::timeout(
        std::time::Duration::from_secs(120),
        forbidden_first_page_and_mutations(),
    )
    .await
    .context("forbidden_first_page_and_mutations stalled for 120s")?
}

async fn forbidden_first_page_and_mutations() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/", listener.local_addr()?);
    let server = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 4096];
                let _ = socket.read(&mut request).await;
                let body = "<title>private</title><button>secret</button><input><select><option>a</option></select>";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    let session = BrowserSession::launch_with_options(BrowserLaunchOptions::default()).await?;
    let page = session.primary_page().await?;
    page.navigate(&url).await?;
    let mut actor = BrowserActor::new(None);
    actor.session = Some(session);
    actor.policy = UrlPolicy {
        allowed_domains: vec!["example.com".into()],
        ..Default::default()
    };
    // This is the attach path before any observation: session exists, page=None.
    assert!(
        actor.get_state(false).await.is_err(),
        "first observation leaked forbidden page"
    );
    for action in [
        "coordinates",
        "type_at",
        "paste_at",
        "press_key",
        "click",
        "type",
        "select",
        "upload",
        "back",
        "scroll",
        "viewport",
        "html",
    ] {
        page.navigate(&url).await?;
        actor.page = Some(page.clone());
        let result = match action {
            "type_at" | "paste_at" => {
                let (reply, rx) = oneshot::channel();
                let (x, y, text, clear) = (10.0, 10.0, "private".into(), true);
                actor
                    .dispatch(if action == "type_at" {
                        Command::TypeAtCoordinates {
                            x,
                            y,
                            text,
                            clear,
                            reply,
                        }
                    } else {
                        Command::PasteAtCoordinates {
                            x,
                            y,
                            text,
                            clear,
                            reply,
                        }
                    })
                    .await;
                rx.await?.map(|_| ())
            }
            "coordinates" | "press_key" | "scroll" => {
                let (reply, rx) = oneshot::channel();
                let command = match action {
                    "coordinates" => Command::ClickCoordinates {
                        x: 10.0,
                        y: 10.0,
                        reply,
                    },
                    "press_key" => Command::PressKey {
                        key: "Enter".into(),
                        reply,
                    },
                    _ => Command::Scroll {
                        direction: "down".into(),
                        reply,
                    },
                };
                actor.dispatch(command).await;
                rx.await?
            }
            "click" => actor.click(1, false).await.map(|_| ()),
            "type" => actor.type_text(1, "private").await.map(|_| ()),
            "select" => actor
                .select_option(1, Some("a".into()), None, None)
                .await
                .map(|_| ()),
            "upload" => actor
                .upload_files(None, Some("input"), &["Cargo.toml".into()])
                .await
                .map(|_| ()),
            "back" => actor.go_back().await.map(|_| ()),
            "viewport" => actor.set_viewport(400, 300, false).await.map(|_| ()),
            _ => actor.get_html(None).await.map(|_| ()),
        };
        assert!(result.is_err(), "{action} acted on a forbidden page");
        assert_eq!(page.state().await?.url, "about:blank");
    }
    // A page may script-navigate after a successful observation and before an
    // indexed action. The previously valid selector must not permit that action.
    page.navigate("data:text/html,<button>allowed before redirect</button>")
        .await?;
    actor.page = Some(page.clone());
    actor.get_state(false).await?;
    page.evaluate_json(&format!(
        "setTimeout(() => location.href = {}, 0); true",
        serde_json::to_string(&url)?
    ))
    .await?;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while page.state().await?.url != url {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    assert!(actor.click(1, false).await.is_err());
    assert_eq!(page.state().await?.url, "about:blank");
    // A tab that has closed shows nothing any more: a blank one takes its place.
    actor
        .session
        .as_ref()
        .unwrap()
        .close_tab(&page.target_id())
        .await?;
    let html = actor.get_html(None).await?;
    assert!(!html.contains("secret"), "{html}");
    assert_ne!(actor.page.as_ref().unwrap().target_id(), page.target_id());
    actor.close_all().await?;
    server.abort();
    Ok(())
}

/// Serves a page per path: `/opens/<path>` opens a popup on `localhost`, which the
/// tests' policy (`127.0.0.1` only) forbids.
async fn serve() -> Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 4096];
                let read = socket.read(&mut request).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&request[..read]).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("/");
                let script = path.strip_prefix("/opens").map_or(String::new(), |next| {
                    format!("<script>window.open('http://localhost:{port}{next}')</script>")
                });
                let body = format!("<title>{path}</title><input id=draft>{script}");
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    Ok((format!("http://127.0.0.1:{port}"), task))
}

fn loopback_only() -> UrlPolicy {
    UrlPolicy {
        allowed_domains: vec!["127.0.0.1".into()],
        ..Default::default()
    }
}

#[tokio::test]
async fn popups_left_on_a_forbidden_page_are_reset_and_named() -> Result<()> {
    let (base, server) = serve().await?;
    let mut actor = BrowserActor::new(None);
    actor.session = Some(BrowserSession::launch_headless().await?);
    actor.policy = loopback_only();
    // A popup, and a popup of that popup.
    actor
        .navigate(&format!("{base}/opens/opens/last"), false)
        .await?;
    let mut notices = Vec::new();
    let mut tabs = Vec::new();
    for _ in 0..20 {
        let state = actor.get_state(false).await?;
        notices.extend(state.notices);
        tabs = state.tabs;
        if notices.len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let urls: Vec<String> = actor
        .session
        .as_ref()
        .expect("session")
        .tabs(None)
        .await?
        .into_iter()
        .map(|tab| tab.url)
        .collect();
    actor.close_all().await?;
    server.abort();
    assert_eq!(notices.len(), 2, "{notices:?}");
    for notice in &notices {
        assert!(
            notice.starts_with("[blocked: localhost is not in allowed_domains (127.0.0.1). Tab "),
            "{notice}"
        );
        assert!(notice.ends_with("navigated that tab to about:blank]"));
    }
    assert_eq!(tabs.len(), 3, "a reset tab stays listed: {tabs:?}");
    assert!(
        urls.iter().all(|url| !url.contains("localhost")),
        "{urls:?}"
    );
    Ok(())
}

/// In a tab the user opened, a dialog is ours only while a command of ours acts on that tab.
#[tokio::test]
async fn a_users_dialog_waits_for_the_user_in_a_tab_we_have_used() -> Result<()> {
    let owner = BrowserSession::launch_headless().await?;
    // The owner is a person who has not answered yet.
    owner.dialog_switch().accept(false);
    let theirs = owner.primary_page().await?;
    theirs
        .navigate(
            "data:text/html,<title>-</title><button onclick=\"document.title = 'deleted:' + \
             confirm('Delete?')\">Delete</button>",
        )
        .await?;

    let (tx, rx) = mpsc::channel(8);
    let (shutdown_tx, shutdown_rx) = mpsc::unbounded_channel();
    let mut actor = BrowserActor::new(None);
    actor.policy = UrlPolicy::default();
    let session = BrowserSession::attach(&owner.websocket_url().await).await?;
    actor.shared.watch(&session, None);
    actor.session = Some(session);
    let shared = actor.shared.clone();
    let task = tokio::spawn(actor.run(rx, shutdown_rx));
    let actor = ActorHandle {
        tx,
        shutdown_tx,
        shared,
    };

    // It drives their tab, and is done.
    let elements = actor.get_state(false).await?.elements;
    assert_eq!(elements[0].text, "Delete");
    let click = "setTimeout(() => document.querySelector('button').click(), 50); true";
    theirs.evaluate_json(click).await?;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(actor.take_notices().await?, Vec::<String>::new());

    // The tools say so instead of hanging, and other tabs work.
    let quick = std::time::Duration::from_secs(5);
    let held = tokio::time::timeout(quick, actor.get_state(false)).await?;
    let held = held.expect_err("their dialog is open").to_string();
    assert!(
        held.contains(r#"a JavaScript confirm is open: "Delete?""#),
        "{held}"
    );
    let tabs = tokio::time::timeout(quick, actor.list_tabs()).await??;
    assert_eq!(tabs.len(), 1, "still listed: {tabs:?}");

    owner.dialog_switch().accept(true);
    tokio::time::timeout(quick, async {
        while theirs.state().await?.title != "deleted:true" {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        anyhow::Ok(())
    })
    .await??;
    let answered = owner.take_notices();
    owner.dialog_switch().accept(false);

    // Our own click there raises our own dialog.
    tokio::time::timeout(quick, actor.click(0, false)).await??;
    let accepted = actor.take_notices().await?;
    actor.shutdown().await?;
    task.await?;
    owner.close().await?;
    let line = r#"[dialog confirm] "Delete?" (accepted)"#;
    assert_eq!(answered, [line], "the owner answered");
    assert_eq!(accepted, [line]);
    Ok(())
}

#[tokio::test]
async fn a_tab_its_user_opened_is_never_reset() -> Result<()> {
    let (base, server) = serve().await?;
    let forbidden = base.replace("127.0.0.1", "localhost") + "/theirs";
    let owner = BrowserSession::launch_headless().await?;
    let theirs = owner.primary_page().await?;
    theirs.navigate(&forbidden).await?;
    theirs.evaluate_json("draft.value = 'unsent'; true").await?;

    let mut actor = BrowserActor::new(None);
    actor.session = Some(BrowserSession::attach(&owner.websocket_url().await).await?);
    actor.policy = loopback_only();
    // Adopting it, naming it, and listing next to it must all leave it alone.
    let adopted = actor.get_state(false).await.unwrap_err().to_string();
    assert!(
        adopted.contains("blocked: localhost is not in allowed_domains (127.0.0.1)"),
        "{adopted}"
    );
    let switched = actor.switch_tab(&theirs.target_id()).await;
    assert!(switched.is_err());
    actor.navigate(&format!("{base}/ours"), true).await?;
    let state = actor.get_state(false).await?;
    assert_eq!(state.page.title, "/ours");
    assert_eq!(state.notices, Vec::<String>::new());
    assert!(state.tabs.iter().all(|tab| !tab.url.contains("localhost")));

    // Our own tab in the same browser is still reset.
    let ours = actor.page.clone().expect("active page");
    ours.navigate(&forbidden).await?;
    let reset = actor.get_state(false).await.unwrap_err().to_string();
    assert!(reset.contains("reset to about:blank"), "{reset}");
    assert_eq!(ours.state().await?.url, "about:blank");

    let draft = theirs.evaluate_json("[location.href, draft.value]").await?;
    actor.close_all().await?;
    owner.close().await?;
    server.abort();
    assert_eq!(draft, serde_json::json!([forbidden, "unsent"]));
    Ok(())
}

#[tokio::test]
async fn in_somebody_elses_browser_a_new_tab_takes_the_place_of_ours() -> Result<()> {
    let (base, server) = serve().await?;
    let owner = BrowserSession::launch_headless().await?;
    let theirs = owner.primary_page().await?;
    theirs.navigate(&format!("{base}/theirs")).await?;

    let mut actor = BrowserActor::new(None);
    actor.session = Some(BrowserSession::attach(&owner.websocket_url().await).await?);
    actor.navigate(&format!("{base}/ours"), true).await?;
    let ours = actor.page.clone().expect("active page").target_id();
    owner.close_tab(&ours).await?;

    let clicked = actor.click(0, false).await.unwrap_err().to_string();
    let current = actor.page.clone().expect("active page").target_id();
    actor.navigate(&format!("{base}/next"), false).await?;
    let notices = actor.take_notices();
    actor.close_all().await?;
    let kept = theirs.state().await?.title;
    owner.close().await?;
    server.abort();
    let id = |target: &str| target[target.len() - 4..].to_owned();
    let line = format!(
        "nothing was sent: tab {}, which was the current one, has closed; tab {} is the current one now",
        id(&ours),
        id(&current)
    );
    assert!(clicked.starts_with(&line), "{clicked}");
    assert_eq!(notices, Vec::<String>::new());
    assert_eq!(kept, "/theirs");
    Ok(())
}

/// The page behind a popup can hold what its user has half written.
#[tokio::test]
async fn a_popup_that_closes_leads_to_its_users_page_only_if_that_was_chosen() -> Result<()> {
    let (base, server) = serve().await?;
    let owner = BrowserSession::launch_headless().await?;
    let theirs = owner.primary_page().await?;
    theirs.navigate(&format!("{base}/theirs")).await?;
    theirs.evaluate_json("draft.value = 'unsent'; true").await?;

    let mut actor = BrowserActor::new(None);
    actor.session = Some(BrowserSession::attach(&owner.websocket_url().await).await?);
    for chosen in [false, true] {
        if chosen {
            actor.switch_tab(&theirs.target_id()).await?;
        }
        theirs.evaluate_json("open('/popup'); true").await?;
        let popup = async {
            loop {
                let mut tabs = actor.list_tabs().await?.into_iter();
                if let Some(tab) = tabs.find(|tab| tab.title == "/popup") {
                    return anyhow::Ok(tab.target_id);
                }
            }
        };
        let popup = tokio::time::timeout(std::time::Duration::from_secs(20), popup).await??;
        actor.switch_tab(&popup).await?;
        owner.close_tab(&popup).await?;
        // The actor's own connection hears of it a little later.
        let session = actor.session.as_ref().expect("session");
        while session.tab(&popup).await.is_ok() {}
        if chosen {
            assert_eq!(actor.get_state(false).await?.page.title, "/theirs");
        } else {
            actor.navigate(&format!("{base}/next"), false).await?;
        }
    }
    let draft = theirs.evaluate_json("[location.pathname, draft.value]");
    let draft = draft.await?;
    actor.close_all().await?;
    owner.close().await?;
    server.abort();
    assert_eq!(draft, serde_json::json!(["/theirs", "unsent"]));
    Ok(())
}

/// Opening the next tab can take longer than a reply waits for its notices.
#[tokio::test]
async fn notices_stay_for_the_next_caller_when_this_one_gives_up_meanwhile() -> Result<()> {
    let session = BrowserSession::launch_headless().await?;
    let page = session.primary_page().await?;
    session.close_tab(&page.target_id()).await?;
    session.note("[dialog alert]".into());
    let mut actor = BrowserActor::new(None);
    (actor.session, actor.page) = (Some(session), Some(page));
    let (reply, caller) = oneshot::channel();
    tokio::join!(actor.dispatch(Command::TakeNotices { reply }), async {
        drop(caller)
    });
    let notices = actor.take_notices();
    actor.close_all().await?;
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(notices[0], "[dialog alert]");
    assert!(notices[1].contains("has closed"), "{notices:?}");
    Ok(())
}

#[tokio::test]
async fn a_users_page_is_replaced_only_once_the_agent_has_chosen_it() -> Result<()> {
    let (base, server) = serve().await?;
    let owner = BrowserSession::launch_headless().await?;
    let theirs = owner.primary_page().await?;
    theirs.navigate(&format!("{base}/theirs")).await?;
    theirs.evaluate_json("draft.value = 'unsent'; true").await?;
    let url = owner.websocket_url().await;
    let next = format!("{base}/next");

    let mut actor = BrowserActor::new(None);
    actor.session = Some(BrowserSession::attach(&url).await?);
    // As its first call, after it has looked at their page, and after it closed its own tab.
    actor.navigate(&next, false).await?;
    actor.page = None;
    assert_eq!(actor.get_state(false).await?.page.title, "/theirs");
    actor.navigate(&next, false).await?;
    let own = actor.page.as_ref().expect("current tab").target_id();
    actor.close_tab(&own).await?;
    assert_ne!(actor.get_state(false).await?.page.title, "/theirs");
    actor.navigate(&next, false).await?;
    let draft = theirs.evaluate_json("[location.pathname, draft.value]");
    let draft = draft.await?;

    actor.switch_tab(&theirs.target_id()).await?;
    actor.navigate(&next, false).await?;
    let chosen = theirs.state().await?.title;
    actor.close_all().await?;
    owner.close().await?;
    server.abort();
    assert_eq!(draft, serde_json::json!(["/theirs", "unsent"]));
    assert_eq!(chosen, "/next");
    Ok(())
}
