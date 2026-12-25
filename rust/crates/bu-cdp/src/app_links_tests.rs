//! Links to other apps where this server may not stop them: a browser somebody else started, and a
//! profile of the user.

use std::time::Duration;

use anyhow::Context;

use super::{on_asked, Under};
use crate::{
    test_help::{serve, told, Served, SomebodysChrome},
    BrowserLaunchOptions, BrowserSession,
};

const TOLD: &str =
    "[The page tried to open ftp://nobody.invalid/ in another app; browser-use stopped it]";

macro_rules! page {
    ($path:literal, $head:literal, $rest:literal) => {
        (
            $path,
            concat!("text/html", $head),
            concat!(
                "<title>-</title><body style='margin:0;font:20px/20px monospace'>\
                 <a href='ftp://nobody.invalid/' style='display:block'>Go</a>\
                 <div onclick=\"document.title='hit'\">Check</div>",
                $rest
            ),
        )
    };
}

/// Their frames of another site cover them.
const PAGES: &[Served] = &[
    page!(
        "/",
        "",
        "<a href='ftp://nobody.invalid/tab' target=_blank style='display:block'>Tab</a>\
         <div onclick=\"window.open('ftp://nobody.invalid/open')\">Open</div>\
         <script>function cover() {\
             const other = location.hostname === 'localhost' ? '127.0.0.1' : 'localhost';\
             (document.querySelector('dialog') ?? document.body).insertAdjacentHTML('beforeend',\
                 `<iframe src='http://${other}:${location.port}/frame' \
                 style='position:fixed;left:0;top:0;width:100vw;height:100vh;border:0'></iframe>`);\
             return new Promise(done => document.querySelector('iframe').onload = () => setTimeout(done, 300));\
         }\
         onmessage = event => document.title = event.data;</script>"
    ),
    (
        "/frame",
        "text/html",
        "<body style='margin:0;font:20px/20px monospace'>\
         <a href='ftp://nobody.invalid/' target=_top style='display:block'>Go</a>\
         <div onclick=\"top.postMessage('hit', '*')\">Check</div>",
    ),
    page!("/no-origin", "\r\nContent-Security-Policy: sandbox allow-scripts", ""),
    (
        "/svg",
        "image/svg+xml",
        "<svg xmlns='http://www.w3.org/2000/svg' onclick=\"document.title='hit'\"><title>-</title>\
         <rect width='300' height='300'/></svg>",
    ),
    page!("/swallows", "", "<script>addEventListener('mousemove', event => event.stopImmediatePropagation(), true)</script>"),
    page!(
        "/removes",
        "",
        "<script>new MutationObserver(() => document.querySelectorAll('html > :not(head, body)').forEach(added => added.remove()))\
         .observe(document.documentElement, { childList: true })</script>"
    ),
    page!("/tiny", "", "<style>html { zoom: .25 } body { zoom: 4 }</style>"),
];

/// The frame is in a dialog that keeps the rest of the page from the mouse.
const MODAL: &str = "document.querySelector('iframe')?.remove(); \
    document.body.append(document.createElement('dialog')); \
    document.querySelector('dialog').showModal(); cover()";

#[tokio::test]
async fn input_that_chromes_prompt_swallows_fails_until_another_site_is_open() -> anyhow::Result<()>
{
    let port = serve(PAGES).await?;
    let owner = SomebodysChrome::start().await?;
    let guest = owner.attach().await?;
    let page = guest.primary_page().await?;
    guest.drive(&page)?;
    page.navigate(&format!("http://127.0.0.1:{port}/")).await?;
    let lost = |sent: anyhow::Result<()>, link: &str| {
        let lost = sent.expect_err("Chrome dropped it").to_string();
        assert!(
            lost.contains(&format!("Chrome shows a prompt for {link}, ")),
            "{lost}"
        );
    };

    // The prompt is over the new tab, not over this one.
    page.click_coordinates(10.0, 50.0).await?;
    let asked = told(&guest).await;
    assert!(
        asked
            .starts_with("[The page asked Chrome to open ftp://nobody.invalid/tab in another app."),
        "{asked}"
    );
    let tabs = guest.tabs(Some(&page)).await?;
    let new = tabs.iter().find(|tab| !tab.active).expect("a new tab");
    let new = guest.switch_tab(&new.target_id).await?;
    lost(
        new.click_coordinates(10.0, 30.0).await,
        "ftp://nobody.invalid/tab",
    );
    new.navigate(&format!("http://localhost:{port}/")).await?;
    new.click_coordinates(10.0, 30.0).await?;
    assert_eq!(new.state().await?.title, "hit");
    guest.close_tab(&new.target_id()).await?;
    guest.drive(&page)?;
    page.click_coordinates(10.0, 30.0).await?;
    assert_eq!(page.state().await?.title, "hit");

    page.click_coordinates(10.0, 10.0).await?;
    let asked = told(&guest).await;
    assert!(asked.contains("ftp://nobody.invalid/ in"), "{asked}");
    // The prompt itself takes Chrome a moment.
    tokio::time::sleep(Duration::from_millis(500)).await;
    page.evaluate_json("document.title = '-'").await?;
    for before in ["", "cover()", MODAL] {
        page.evaluate_json(before).await?;
        for sent in [
            page.click_coordinates(10.0, 30.0).await,
            page.press_key("Enter").await,
        ] {
            lost(sent, "ftp://nobody.invalid/");
        }
        assert_eq!(page.state().await?.title, "-", "it was lost");
    }

    page.navigate(&format!("http://localhost:{port}/svg"))
        .await?;
    page.click_coordinates(10.0, 30.0).await?;
    assert_eq!(page.state().await?.title, "hit");
    owner.end(guest).await
}

/// Chrome shows no prompt for a link that no app is there for, or not any more.
#[tokio::test]
async fn a_page_that_gets_its_input_is_not_taken_for_one_under_a_prompt() -> anyhow::Result<()> {
    let port = serve(PAGES).await?;
    let session = BrowserSession::launch_headless().await?;
    let page = session.primary_page().await?;
    for (path, before) in [
        ("", ""),
        ("", "cover()"),
        ("", MODAL),
        ("svg", ""),
        ("swallows", ""),
        ("removes", ""),
        ("tiny", ""),
    ] {
        page.navigate(&format!("http://127.0.0.1:{port}/{path}"))
            .await?;
        page.evaluate_json(before).await?;
        for _ in 0..2 {
            on_asked(
                &session.events,
                &page.target_id(),
                Under::Tab,
                &"zzz:x".into(),
            );
            page.evaluate_json("document.title = '-'").await?;
            let sent = page.click_coordinates(10.0, 30.0).await;
            sent.with_context(|| format!("{path} {before}"))?;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(page.state().await?.title, "hit", "{path} {before}");
        }
        let left = page
            .evaluate_json("document.querySelectorAll('html > :not(head, body), svg > div').length")
            .await?;
        assert_eq!(left, 0, "nothing of ours stays in the page");
    }
    session.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_block_list_spares_what_the_browser_opens_itself() -> anyhow::Result<()> {
    let port = serve(PAGES).await?;
    let file = std::env::temp_dir().join(format!("bu-app-links-{}.html", std::process::id()));
    std::fs::write(&file, "<title>file</title>")?;
    let session = BrowserSession::launch_headless().await?;
    let page = session.primary_page().await?;
    let site = format!("http://localhost:{port}/");
    for (url, title) in [
        ("data:text/html,<title>data</title>".to_owned(), "data"),
        (format!("file://{}", file.display()), "file"),
        ("chrome://version".to_owned(), "About Version"),
        (format!("view-source:{site}"), ""),
        ("about:blank".to_owned(), ""),
        (site, "-"),
    ] {
        page.navigate(&url).await?;
        let state = page.state().await?;
        assert_eq!(
            (state.title.as_str(), state.load_error),
            (title, None),
            "{url}"
        );
    }
    for (script, title) in [
        ("location.href = 'javascript:void(document.title = 1)'", "1"),
        (
            "location.href = URL.createObjectURL(new Blob(['<title>blob</title>'], {type: 'text/html'}))",
            "blob",
        ),
    ] {
        page.evaluate_json(script).await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(page.state().await?.title, title);
    }
    assert!(session.take_notices().is_empty());
    session.close().await?;
    std::fs::remove_file(file)?;
    Ok(())
}

/// The second profile is the user's, so there is no block list in it, but links are stopped all the
/// same.
#[tokio::test]
async fn a_clicked_link_leaves_its_page_alone_on_any_profile() -> anyhow::Result<()> {
    let port = serve(PAGES).await?;
    let profile = std::env::temp_dir().join(format!("bu-app-links-own-{}", std::process::id()));
    for user_data_dir in [None, Some(profile.clone())] {
        let options = BrowserLaunchOptions {
            user_data_dir,
            ..Default::default()
        };
        let session = BrowserSession::launch_with_options(options).await?;
        let page = session.primary_page().await?;
        let site = format!("http://127.0.0.1:{port}");
        // No `navigate` event tells of a link in any but the first of these.
        for (url, before) in [
            (format!("{site}/"), ""),
            (format!("{site}/"), "cover()"),
            (format!("{site}/no-origin"), ""),
            // A click within the click must not cost the first one its listener.
            (
                format!("{site}/no-origin"),
                "addEventListener('click', event => { if (event.isTrusted) document.body.click(); })",
            ),
            (
                format!("{site}/"),
                "document.body.innerHTML = `<iframe sandbox='allow-scripts allow-popups' \
                 style='position:fixed;left:0;top:0;border:0'></iframe>`; \
                 fetch('/frame').then(page => page.text()).then(page => new Promise(done => { \
                     const frame = document.querySelector('iframe'); \
                     frame.srcdoc = page.replace('_top', '_blank'); \
                     frame.onload = () => setTimeout(done, 300); \
                 }))",
            ),
            (
                "data:text/html,<body style='margin:0;font:20px/20px monospace'>\
                 <svg width=300 height=20 style='display:block'><a href='ftp://nobody.invalid/'>\
                 <rect width=300 height=20 /></a></svg><div onclick=\"document.title='hit'\">Check</div>"
                    .into(),
                "",
            ),
            (
                "data:text/html,<body style='margin:0;font:20px/20px monospace'>\
                 <svg width=300 height=20 style='display:block'><a xlink:href=' ftp://nobody.invalid/'>\
                 <rect width=300 height=20 /></a></svg><div onclick=\"document.title='hit'\">Check</div>"
                    .into(),
                "",
            ),
        ] {
            page.navigate(&url).await?;
            page.evaluate_json(before).await?;
            page.click_coordinates(10.0, 10.0).await?;
            assert_eq!(told(&session).await, TOLD, "{url} {before}");
            page.click_coordinates(10.0, 30.0).await?;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(page.state().await?.title, "hit", "{url} {before}");
        }

        // These lead nowhere, and not to another app.
        page.navigate(
            "data:text/html,<title>-</title><body style='margin:0;font:20px/20px monospace'>\
             <a href='ftp://nobody.invalid/' id=routed style='display:block'>Routed</a>\
             <a href='ftp://nobody.invalid/' onclick='return false' style='display:block'>Own</a>\
             <a href='ftp://nobody.invalid/' contenteditable style='display:block'>Text</a>\
             <a href='/next' style='display:block'>Next</a>",
        )
        .await?;
        page.click_coordinates(10.0, 30.0).await?;
        // The page adds this one after ours was there, and leaves alone what somebody else handled.
        page.evaluate_json(
            "addEventListener('click', event => { \
                if (event.defaultPrevented || event.target.id != 'routed') return; \
                event.preventDefault(); \
                document.title = 'routed'; \
            })",
        )
        .await?;
        page.click_coordinates(10.0, 10.0).await?;
        assert_eq!(page.state().await?.title, "routed");
        for y in [50.0, 70.0] {
            page.click_coordinates(10.0, y).await?;
        }
        page.navigate(&site).await?;
        assert!(session.take_notices().is_empty());

        // A block list stops the first page of a tab. Without one the tab itself is remembered.
        page.click_coordinates(10.0, 70.0).await?;
        let asked = told(&session).await;
        assert_eq!(
            asked.matches("ftp://nobody.invalid/open").count(),
            1,
            "{asked}"
        );
        if profile.exists() {
            let tabs = session.tabs(Some(&page)).await?;
            let new = tabs.iter().find(|tab| !tab.active).expect("a new tab");
            let new = session.switch_tab(&new.target_id).await?;
            let lost = new.click_coordinates(10.0, 10.0).await.expect_err("lost");
            assert!(
                lost.to_string().contains("ftp://nobody.invalid/open"),
                "{lost}"
            );
        }
        session.close().await?;
    }
    let written = std::fs::read_to_string(profile.join("Default/Preferences"))?;
    std::fs::remove_dir_all(profile)?;
    assert!(!written.contains("url_blocklist"));
    Ok(())
}

#[cfg(target_os = "linux")]
const MAIL: &str = "<body style='margin:0;font:20px/20px monospace'>\
    <a href='mailto:help@example.com' style='display:block'>Mail</a>\
    <div onclick=\"document.body.append(Object.assign(document.createElement('iframe'), \
    {src: 'mailto:frame@example.com'}))\">Frame</div>";

/// Chrome starts the mail app without asking, so this one must never run on somebody's desktop.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_mail_link_starts_no_mail_app() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("bu-app-links-mail-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let started = dir.join("started");
    // Chrome runs the first one for `mailto:` and the second one for anything else.
    for name in ["xdg-email", "xdg-open"] {
        let stub = dir.join(name);
        std::fs::write(
            &stub,
            format!("#!/bin/sh\necho \"$1\" >> {}\n", started.display()),
        )?;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))?;
    }
    let path = std::env::var("PATH")?;
    std::env::set_var("PATH", format!("{}:{path}", dir.display()));
    // On a profile of the user nothing stops a frame, which proves that the stub would be started.
    let ours = BrowserSession::launch_headless().await;
    let users = BrowserSession::launch_with_options(BrowserLaunchOptions {
        user_data_dir: Some(dir.join("profile")),
        ..Default::default()
    })
    .await;
    std::env::set_var("PATH", path);
    let port = serve(&[
        ("/", "text/html", MAIL),
        (
            "/no-origin",
            "text/html\r\nContent-Security-Policy: sandbox allow-scripts",
            MAIL,
        ),
    ])
    .await?;
    for (session, starts) in [(ours?, false), (users?, true)] {
        let page = session.primary_page().await?;
        for path in ["no-origin", ""] {
            page.navigate(&format!("http://127.0.0.1:{port}/{path}"))
                .await?;
            page.click_coordinates(10.0, 10.0).await?;
            assert_eq!(
                told(&session).await,
                "[The page tried to open mailto:help@example.com in another app; browser-use stopped it]"
            );
        }
        page.click_coordinates(10.0, 30.0).await?;
        let mut waits = if starts { 50 } else { 10 };
        while waits > 0 && !started.exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            waits -= 1;
        }
        session.close().await?;
        let ran = std::fs::read_to_string(&started).unwrap_or_default();
        let expected = if starts {
            "mailto:frame@example.com\n"
        } else {
            ""
        };
        assert_eq!(ran, expected);
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
