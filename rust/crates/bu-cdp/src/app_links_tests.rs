//! Links to other apps where this server may not stop them: a browser somebody else started, and a
//! profile of the user.

use std::time::Duration;

use chromiumoxide::browser::{Browser, BrowserConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{discovery, BrowserLaunchOptions, BrowserSession};

/// One page for every path; its frame of another site covers everything once it is told to.
const PAGE: &str = "<title>-</title><body style='margin:0;font:20px/20px monospace'>\
    <a href='ftp://nobody.invalid/' style='display:block'>Go</a>\
    <a href='ftp://nobody.invalid/tab' target=_blank style='display:block'>Tab</a>\
    <div onclick=\"document.title='hit'\">Check</div><input>\
    <script>if (top !== window) onmousedown = () => top.postMessage('framed', '*');\
    onmessage = event => document.title = event.data;\
    function cover() {\
        const other = location.hostname === 'localhost' ? '127.0.0.1' : 'localhost';\
        document.body.insertAdjacentHTML('beforeend', `<iframe src='http://${other}:${location.port}/' \
            style='position:fixed;left:0;top:0;width:100vw;height:100vh;border:0'></iframe>`);\
        return new Promise(done => document.querySelector('iframe').onload = () => setTimeout(done, 300));\
    }</script>";

async fn serve() -> anyhow::Result<u16> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = stream.read(&mut [0; 4096]).await;
                let head =
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all((head.to_owned() + PAGE).as_bytes()).await;
            });
        }
    });
    Ok(port)
}

/// What was said since the last time, once there is something.
async fn told(session: &BrowserSession) -> String {
    for _ in 0..50 {
        let told = session.take_notices();
        if !told.is_empty() {
            return told.join("\n");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    String::new()
}

/// Chrome as a person starts it, with none of our own set-up.
async fn somebodys_chrome() -> anyhow::Result<Browser> {
    let chrome = discovery::chromium_path_from_env().or_else(discovery::find_playwright_chromium);
    let profile = std::env::temp_dir().join(format!("bu-app-links-raw-{}", std::process::id()));
    let config = BrowserConfig::builder().user_data_dir(profile);
    let config = match chrome {
        Some(chrome) => config.chrome_executable(chrome),
        None => config,
    };
    let (browser, mut handler) =
        Browser::launch(config.build().map_err(anyhow::Error::msg)?).await?;
    tokio::spawn(
        async move { while futures_util::StreamExt::next(&mut handler).await.is_some() {} },
    );
    Ok(browser)
}

#[tokio::test]
async fn input_that_chromes_prompt_swallows_fails_until_another_site_is_open() -> anyhow::Result<()>
{
    let port = serve().await?;
    let (one, other) = (
        format!("http://127.0.0.1:{port}/"),
        format!("http://localhost:{port}/"),
    );
    let mut owner = somebodys_chrome().await?;
    let guest = BrowserSession::attach(owner.websocket_address()).await?;
    let page = guest.primary_page().await?;
    guest.drive(&page)?;
    page.navigate(&one).await?;
    let marked = || {
        guest
            .events
            .app_links()
            .asked()
            .contains_key(&page.target_id())
    };

    // The prompt is over the new tab, not over this one.
    page.click_coordinates(10.0, 30.0).await?;
    let asked = told(&guest).await;
    assert!(
        asked
            .starts_with("[The page asked Chrome to open ftp://nobody.invalid/tab in another app."),
        "{asked}"
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    page.click_coordinates(10.0, 50.0).await?;
    assert_eq!(page.state().await?.title, "hit");
    assert!(!marked(), "input arrived, so nothing holds it");

    page.click_coordinates(10.0, 10.0).await?;
    let asked = told(&guest).await;
    assert!(asked.contains("ftp://nobody.invalid/ in"), "{asked}");
    // The prompt itself takes Chrome a moment.
    tokio::time::sleep(Duration::from_millis(500)).await;
    page.evaluate_json("document.title = '-'").await?;
    for covered in [false, true] {
        if covered {
            page.evaluate_json("cover()").await?;
        }
        let click = page.click_coordinates(10.0, 50.0).await;
        for lost in [click, page.press_key("Enter").await] {
            let lost = lost.expect_err("Chrome dropped it").to_string();
            assert!(
                lost.contains("Chrome shows a prompt for ftp://nobody.invalid/, "),
                "{lost}"
            );
        }
        assert_eq!(page.state().await?.title, "-", "it was lost");
    }

    // Another site ends it. Its own page does not hear of the mouse under a frame either.
    page.navigate(&other).await?;
    page.evaluate_json("cover()").await?;
    assert!(marked());
    page.click_coordinates(10.0, 50.0).await?;
    assert_eq!(page.state().await?.title, "framed");
    let left = page
        .evaluate_json("document.querySelectorAll('html > :not(head, body)').length")
        .await?;
    assert_eq!(left, 0, "nothing of ours stays in the page");

    let profile = owner
        .config()
        .and_then(|config| config.user_data_dir.clone());
    owner.close().await?;
    owner.wait().await?;
    std::fs::remove_dir_all(profile.expect("a profile"))?;
    Ok(())
}

#[tokio::test]
async fn the_block_list_spares_what_the_browser_opens_itself() -> anyhow::Result<()> {
    let port = serve().await?;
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

/// The profile is the user's, so there is no block list in it, but links are stopped all the same.
#[tokio::test]
async fn a_profile_of_the_user_is_left_as_it_is_and_its_pages_still_listen() -> anyhow::Result<()> {
    let port = serve().await?;
    let profile = std::env::temp_dir().join(format!("bu-app-links-own-{}", std::process::id()));
    let options = BrowserLaunchOptions {
        user_data_dir: Some(profile.clone()),
        ..Default::default()
    };
    let session = BrowserSession::launch_with_options(options).await?;
    let page = session.primary_page().await?;
    page.navigate(&format!("http://127.0.0.1:{port}/")).await?;
    page.click_coordinates(10.0, 10.0).await?;
    assert_eq!(
        told(&session).await,
        "[The page tried to open ftp://nobody.invalid/ in another app; browser-use stopped it]"
    );
    page.click_coordinates(10.0, 50.0).await?;
    assert_eq!(page.state().await?.title, "hit");

    // No listener hears of the first page of a tab: there the tab itself is remembered.
    page.click_coordinates(10.0, 30.0).await?;
    let asked = told(&session).await;
    assert_eq!(
        asked.matches("ftp://nobody.invalid/tab").count(),
        1,
        "{asked}"
    );
    let tabs = session.tabs(Some(&page)).await?;
    let new = tabs.iter().find(|tab| !tab.active).expect("a new tab");
    let new = session.switch_tab(&new.target_id).await?;
    let lost = new.click_coordinates(10.0, 10.0).await.expect_err("lost");
    assert!(
        lost.to_string().contains("ftp://nobody.invalid/tab"),
        "{lost}"
    );
    session.close().await?;
    let written = std::fs::read_to_string(profile.join("Default/Preferences"))?;
    std::fs::remove_dir_all(profile)?;
    assert!(!written.contains("url_blocklist"));
    Ok(())
}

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
    // A profile without the block list proves that the stub would have been started.
    let ours = BrowserSession::launch_headless().await;
    let users = BrowserSession::launch_with_options(BrowserLaunchOptions {
        user_data_dir: Some(dir.join("profile")),
        ..Default::default()
    })
    .await;
    std::env::set_var("PATH", path);
    for (session, starts) in [(ours?, false), (users?, true)] {
        let page = session.primary_page().await?;
        page.navigate(
            "data:text/html,<body style='margin:0;font:20px/20px monospace'>\
             <a href='mailto:help@example.com' style='display:block'>Mail</a>\
             <div onclick=\"document.body.append(Object.assign(document.createElement('iframe'), \
             {src: 'mailto:frame@example.com'}))\">Frame</div>",
        )
        .await?;
        page.click_coordinates(10.0, 10.0).await?;
        page.click_coordinates(10.0, 30.0).await?;
        let mut waits = if starts { 50 } else { 10 };
        while waits > 0 && !started.exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            waits -= 1;
        }
        let stopped = told(&session).await;
        assert!(
            stopped.starts_with(
                "[The page tried to open mailto:help@example.com in another app; browser-use stopped it]"
            ),
            "{stopped}"
        );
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
