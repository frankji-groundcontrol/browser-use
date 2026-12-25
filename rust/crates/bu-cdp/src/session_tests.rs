use super::BrowserSession;

struct LocalHttpFixture {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl LocalHttpFixture {
    async fn start() -> anyhow::Result<Self> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0u8; 2048];
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    stream.read(&mut request),
                )
                .await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
            }
        });
        Ok(Self { url, task })
    }
}

impl Drop for LocalHttpFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn disable_security_environment_allows_cross_origin_requests() -> anyhow::Result<()> {
    let origin = LocalHttpFixture::start().await?;
    let cross_origin = LocalHttpFixture::start().await?;
    let original = std::env::var_os("BROWSER_USE_DISABLE_SECURITY");
    std::env::set_var("BROWSER_USE_DISABLE_SECURITY", "true");
    let mut options = crate::BrowserLaunchOptions::from_env();
    match original {
        Some(value) => std::env::set_var("BROWSER_USE_DISABLE_SECURITY", value),
        None => std::env::remove_var("BROWSER_USE_DISABLE_SECURITY"),
    }
    options.headless = true;
    options.user_data_dir = None;
    options.cdp_url = None;
    let session = BrowserSession::launch_with_options(options).await?;
    let page = session.primary_page().await?;
    page.navigate(&origin.url).await?;
    let allowed = page
        .evaluate_json(&format!(
            "fetch({}).then(r => r.text()).then(t => t === 'ok').catch(() => false)",
            serde_json::to_string(&cross_origin.url)?
        ))
        .await?;
    let command_line = session
        .browser
        .read()
        .await
        .execute(
            chromiumoxide::cdp::browser_protocol::browser::GetBrowserCommandLineParams::default(),
        )
        .await?;
    session.close().await?;
    assert_eq!(
        allowed, true,
        "explicit opt-in must disable Chromium's CORS check"
    );
    assert_eq!(
        command_line
            .arguments
            .iter()
            .rev()
            .find(|arg| arg.starts_with("--disable-features=")),
        Some(&"--disable-features=TranslateUI,IsolateOrigins,site-per-process".to_owned()),
        "security opt-in must preserve the dependency's default disabled feature",
    );
    Ok(())
}

#[tokio::test]
async fn security_opt_in_never_changes_an_attached_browser() -> anyhow::Result<()> {
    let origin = LocalHttpFixture::start().await?;
    let cross_origin = LocalHttpFixture::start().await?;
    let owner = BrowserSession::launch_headless().await?;
    let page = owner.primary_page().await?;
    page.navigate(&origin.url).await?;
    let expression = format!(
        "fetch({}).then(() => true).catch(() => false)",
        serde_json::to_string(&cross_origin.url)?
    );
    assert_eq!(page.evaluate_json(&expression).await?, false);

    let websocket_url = owner.browser.read().await.websocket_address().clone();
    let attached = BrowserSession::launch_with_options(crate::BrowserLaunchOptions {
        disable_security: true,
        cdp_url: Some(websocket_url),
        ..Default::default()
    })
    .await?;
    let attached_page = attached.primary_page().await?;
    let still_restricted = attached_page.evaluate_json(&expression).await?;
    attached.close().await?;
    owner.close().await?;
    assert_eq!(
        still_restricted, false,
        "attach must retain the owner's CORS policy"
    );
    Ok(())
}

struct CdpProxy {
    url: String,
    disconnect: Option<tokio::sync::oneshot::Sender<bool>>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl CdpProxy {
    async fn start(upstream_url: &str) -> anyhow::Result<Self> {
        use tokio::io::AsyncWriteExt;

        let mut endpoint = url::Url::parse(upstream_url)?;
        let upstream = format!(
            "{}:{}",
            endpoint.host_str().unwrap(),
            endpoint.port().unwrap()
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        endpoint
            .set_port(Some(listener.local_addr()?.port()))
            .unwrap();
        let (disconnect, closed) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await?;
            let mut browser = tokio::net::TcpStream::connect(upstream).await?;
            tokio::select! {
                result = tokio::io::copy_bidirectional(&mut client, &mut browser) => { result?; }
                clean_close = closed => {
                    if clean_close == Ok(true) {
                        client.write_all(&[0x88, 0]).await?;
                    }
                    client.shutdown().await?;
                }
            }
            Ok(())
        });
        Ok(Self {
            url: endpoint.to_string(),
            disconnect: Some(disconnect),
            task,
        })
    }

    fn disconnect(&mut self, clean: bool) {
        self.disconnect.take().unwrap().send(clean).unwrap();
    }
}

impl Drop for CdpProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn connection_check_detects_disconnect(clean_close: bool) -> anyhow::Result<()> {
    let owner = BrowserSession::launch_headless().await?;
    let websocket_url = owner.browser.read().await.websocket_address().clone();
    let mut proxy = CdpProxy::start(&websocket_url).await?;
    let attached = BrowserSession::attach(&proxy.url).await?;
    assert!(attached.is_healthy());
    proxy.disconnect(clean_close);
    let connected = attached.check_connection().await;
    drop(attached);
    owner.close().await?;
    assert!(
        !connected,
        "next connection check must detect CDP disconnect (clean close: {clean_close})"
    );
    Ok(())
}

#[tokio::test]
async fn websocket_transport_failure_invalidates_session_health() -> anyhow::Result<()> {
    connection_check_detects_disconnect(false).await
}

#[tokio::test]
async fn next_connection_check_detects_a_clean_websocket_close() -> anyhow::Result<()> {
    connection_check_detects_disconnect(true).await
}

/// Only full Chrome tells: Playwright's headless shell reports every tab as visible.
async fn visibility(page: &crate::BrowserPage) -> anyhow::Result<serde_json::Value> {
    page.evaluate_json("document.visibilityState").await
}

#[tokio::test]
#[cfg(target_os = "macos")] // Linux headless cannot capture a hidden tab without showing it.
async fn a_capture_does_not_switch_the_tab_a_user_is_looking_at() -> anyhow::Result<()> {
    use chromiumoxide::cdp::browser_protocol::target::CreateTargetParams;

    let owner = BrowserSession::launch_headless().await?;
    let shown = owner.primary_page().await?;
    let background = CreateTargetParams::builder()
        .url("about:blank")
        .background(true)
        .build()
        .map_err(anyhow::Error::msg)?;
    let background = owner.browser.read().await.new_page(background).await?;
    let target_id = background.target_id().inner().clone();

    let mut attached = BrowserSession::attach(&owner.websocket_url().await).await?;
    // As in someone's own Chrome, which is not headless: emulated focus also makes a
    // background tab count as visible.
    attached.focus_emulation = false;
    let driven = attached.tab(&target_id).await?;
    driven
        .navigate("data:text/html,<body style='background:teal'>")
        .await?;
    assert_eq!(visibility(&driven).await?, "hidden", "precondition");
    let shot = driven
        .screenshot_image(false, crate::ScreenshotFormat::Png, None)
        .await?;
    let states = (visibility(&shown).await?, visibility(&driven).await?);
    drop(attached);
    owner.close().await?;
    assert!(shot.starts_with(b"\x89PNG"));
    assert_eq!(states, ("visible".into(), "hidden".into()));
    Ok(())
}

/// Chrome never answers a wheel event sent to a hidden tab, so the call took 30 s and failed.
#[tokio::test]
async fn a_hidden_tab_is_shown_to_scroll_a_container_in_it() -> anyhow::Result<()> {
    use chromiumoxide::cdp::browser_protocol::target::CreateTargetParams;

    let owner = BrowserSession::launch_headless().await?;
    let background = CreateTargetParams::builder()
        .url("about:blank")
        .background(true)
        .build()
        .map_err(anyhow::Error::msg)?;
    let background = owner.browser.read().await.new_page(background).await?;
    let mut attached = BrowserSession::attach(&owner.websocket_url().await).await?;
    // As in someone's own Chrome; see the capture test above.
    attached.focus_emulation = false;
    let driven = attached.tab(background.target_id().inner()).await?;
    driven
        .navigate(
            "data:text/html,<body style='margin:0;overflow:hidden'><div id=s \
             style='height:100vh;overflow:auto'><div style='height:3000px'></div></div></body>",
        )
        .await?;
    assert_eq!(visibility(&driven).await?, "hidden", "precondition");
    tokio::time::timeout(std::time::Duration::from_secs(5), driven.scroll("down")).await??;
    let mut top = serde_json::Value::Null;
    for _ in 0..40 {
        top = driven.evaluate_json("s.scrollTop").await?;
        if top != 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    drop(attached);
    owner.close().await?;
    assert_ne!(top, 0);
    Ok(())
}

/// Answers `/file` with a download, `/never` not at all, and anything else with a page.
async fn serve_files() -> anyhow::Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            // Side by side: Chrome also opens connections that it sends nothing on.
            tokio::spawn(async move {
                let mut request = [0; 2048];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&request[..read]).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("/");
                let kind = match path {
                    "/never" => std::future::pending().await,
                    "/file" => "application/zip\r\nContent-Disposition: attachment; filename=a.zip",
                    _ => "text/html",
                };
                let body = format!("<title>{path}</title>");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    Ok(base)
}

#[tokio::test]
async fn a_download_or_a_silent_server_is_no_page_and_spares_the_next_one() -> anyhow::Result<()> {
    use chromiumoxide::cdp::browser_protocol::browser::{
        SetDownloadBehaviorBehavior, SetDownloadBehaviorParams,
    };

    let base = serve_files().await?;
    let session = BrowserSession::launch_headless().await?;
    let page = session.primary_page().await?;
    // The test leaves no file behind.
    let deny = SetDownloadBehaviorParams::new(SetDownloadBehaviorBehavior::Deny);
    page.page.execute(deny).await?;
    page.navigate(&format!("{base}/first")).await?;
    let mut said = Vec::new();
    for (path, seconds) in [("/file", 4), ("/never", 24)] {
        let url = format!("{base}{path}");
        let limit = std::time::Duration::from_secs(seconds);
        said.push(tokio::time::timeout(limit, page.navigate(&url)).await?);
        assert_eq!(page.state().await?.title, "/first", "{path}");
        let limit = std::time::Duration::from_secs(4);
        for next in ["/second", "/first"] {
            let url = format!("{base}{next}");
            assert_eq!(
                tokio::time::timeout(limit, page.navigate(&url)).await??,
                None
            );
            assert_eq!(page.state().await?.title, next, "after {path}");
        }
    }
    session.close().await?;
    let said: Vec<String> = said
        .into_iter()
        .map(|result| result.expect_err("no page").to_string())
        .collect();
    assert!(said[0].contains("its download has started"), "{said:?}");
    assert!(said[1].contains("sent no page within 20s"), "{said:?}");
    Ok(())
}

/// Chromium ends a script that waits while the next document takes over.
#[tokio::test]
async fn a_page_that_moves_on_while_it_is_read_is_read_again() -> anyhow::Result<()> {
    let base = serve_files().await?;
    let next = base.replace("127.0.0.1", "localhost") + "/next";
    let session = BrowserSession::launch_headless().await?;
    let page = session.primary_page().await?;
    let read = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        for whole in [false, true] {
            page.navigate(&format!("{base}/first")).await?;
            // Busy, so that a script has to wait, until another process shows the next page.
            page.evaluate_json(&format!(
                "setTimeout(() => {{ location.href = '{next}'; \
                 const end = Date.now() + 3000; while (Date.now() < end); }}, 50); true"
            ))
            .await?;
            while !match whole {
                true => page.content().await?.contains("/next"),
                false => page.state().await?.title == "/next",
            } {}
        }
        anyhow::Ok(())
    })
    .await;
    session.close().await?;
    read?
}

#[tokio::test]
async fn a_launched_browser_shows_the_tab_being_driven() -> anyhow::Result<()> {
    let session = BrowserSession::launch_headless().await?;
    let first = session.primary_page().await?;
    assert_eq!(visibility(&first).await?, "visible", "starting tab");
    let page = "data:text/html,<input id=i autofocus><div style='height:3000px'></div>";
    first.navigate(page).await?;
    let second = session.new_page().await?;
    assert_eq!(visibility(&second).await?, "visible", "new tab");
    let first = session.switch_tab(&first.target_id()).await?;
    assert_eq!(visibility(&first).await?, "visible", "switched tab");
    first.evaluate_json("i.focus(); true").await?;
    for key in ["a", "b"] {
        first.press_key(key).await?;
    }
    first.scroll("down").await?;
    let result = first.evaluate_json("[i.value, scrollY > 0]").await?;
    session.close().await?;
    assert_eq!(result, serde_json::json!(["ab", true]));
    Ok(())
}

/// It waited a second for a tab that nobody was opening.
#[tokio::test]
async fn a_new_tab_takes_the_place_of_the_last_one_at_once() -> anyhow::Result<()> {
    let session = BrowserSession::launch_headless().await?;
    let mut last = session.primary_page().await?;
    let mut fastest = std::time::Duration::MAX;
    for _ in 0..5 {
        session.close_tab(&last.target_id()).await?;
        let began = std::time::Instant::now();
        last = session.tab_after(&last, &Default::default()).await?;
        fastest = fastest.min(began.elapsed());
    }
    session.close().await?;
    assert!(fastest < std::time::Duration::from_secs(1), "{fastest:?}");
    Ok(())
}

#[tokio::test]
async fn dialogs_in_someone_elses_tabs_stay_theirs() -> anyhow::Result<()> {
    let owner = BrowserSession::launch_headless().await?;
    // The owner is a person who has not answered yet.
    owner.dialog_switch().accept(false);
    let theirs = owner.primary_page().await?;
    let attached = BrowserSession::attach(&owner.websocket_url().await).await?;
    let ours = attached.new_page().await?;
    for (page, text) in [(&theirs, "theirs"), (&ours, "ours")] {
        page.evaluate_json(&format!("setTimeout(() => alert('{text}'), 50); true"))
            .await?;
    }
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(
        attached.take_notices(),
        [r#"[dialog alert] "ours" (accepted)"#]
    );
    assert_eq!(owner.take_notices(), Vec::<String>::new());
    // Still open: turning acceptance back on is what closes it.
    owner.dialog_switch().accept(true);
    tokio::time::timeout(std::time::Duration::from_secs(5), theirs.state()).await??;
    let accepted = owner.take_notices();
    drop(attached);
    owner.close().await?;
    assert_eq!(accepted, [r#"[dialog alert] "theirs" (accepted)"#]);
    Ok(())
}

#[tokio::test]
#[cfg(unix)]
async fn the_sandbox_is_dropped_only_when_chromium_cannot_start_with_it() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let arguments = |session: &BrowserSession| {
        let browser = session.browser.clone();
        async move {
            let command =
                chromiumoxide::cdp::browser_protocol::browser::GetBrowserCommandLineParams::default(
                );
            let line = browser.read().await.execute(command).await?;
            anyhow::Ok(line.result.arguments)
        }
    };
    let session = BrowserSession::launch_headless().await?;
    let line = arguments(&session).await?;
    session.close().await?;
    let sandboxed = !line.iter().any(|argument| argument == "--no-sandbox");
    assert!(sandboxed || cfg!(not(target_os = "macos")), "{line:?}");

    // Stands in for a host whose sandbox does not work.
    let script = std::env::temp_dir().join(format!("bu-no-sandbox-{}.sh", std::process::id()));
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \"$*\" in *--no-sandbox*) exec '{}' \"$@\";; esac\n\
             echo 'No usable sandbox!' >&2\nexit 1\n",
            line[0]
        ),
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let session = BrowserSession::launch_with_options(crate::BrowserLaunchOptions {
        executable_path: Some(script.clone()),
        ..Default::default()
    })
    .await;
    std::fs::remove_file(&script)?;
    let session = session?;
    let line = arguments(&session).await?;
    session.close().await?;
    assert!(line.iter().any(|argument| argument == "--no-sandbox"));
    Ok(())
}
