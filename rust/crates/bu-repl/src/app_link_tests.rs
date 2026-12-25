//! Cells on pages that want to open another app. Only `ftp:`, which nothing opens by itself.

use std::time::Duration;

use anyhow::Result;
use bu_actor::ActorHandle;

use crate::{
    test_server::{html, redirect, Server},
    Mode, Repl,
};

const BUTTON: &str = "<title>-</title><body style='margin:0'><button style='width:100px;height:40px' onclick=\"document.title='hit'\">Check</button>";

async fn server() -> Server {
    Server::start(|path| match path {
        "/loads" => Some(html(format!(
            "{BUTTON}<script>location.href='ftp://nobody.invalid/'</script>"
        ))),
        "/link" => Some(html(format!(
            "{BUTTON}<a href=/away style='display:block'>Go</a>"
        ))),
        "/away" => Some(redirect("ftp://nobody.invalid/")),
        _ => None,
    })
    .await
}

/// Each way for a cell to open a tab, on a page that leaves at once.
#[tokio::test]
async fn a_tab_a_cell_opened_never_leaves_for_another_app() -> Result<()> {
    let server = server().await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Agent);
    for open in [
        "new_tab(url)",
        "switch_tab(cdp('Target.createTarget', url=url)['targetId'])",
        "old = {t['targetId'] for t in list_tabs()}; js(f'void window.open({json.dumps(url)})'); wait(0.5); \
         switch_tab(next(t for t in list_tabs() if t['targetId'] not in old))",
    ] {
        let code = format!(
            "import json; url = {:?}; {open}; wait_for_load(); wait(0.3); click_at_xy(50, 20); print(js('document.title'))",
            server.url("/loads")
        );
        let cell = repl.exec(&code, Duration::from_secs(60)).await;
        assert!(!cell.failed, "{open}: {}", cell.output);
        assert_eq!(
            cell.output,
            "[The page tried to open ftp://nobody.invalid/ in another app; browser-use stopped it]\nhit\n",
            "{open}"
        );
    }
    actor.shutdown().await?;
    Ok(())
}

/// A middle click asks for a new tab, which would show an error page.
#[tokio::test]
async fn a_middle_click_opens_no_tab_for_another_app() -> Result<()> {
    let server = Server::start(|_| {
        Some(html(
            "<body style='margin:0;font:20px/20px monospace'>\
             <a href='ftp://nobody.invalid/' style='display:block'>App</a><a href=/next style='display:block'>Next</a>",
        ))
    })
    .await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Agent);
    let code = format!(
        "goto_url({:?}); wait_for_load()\n\
         for y, button in ((10, 'middle'), (10, 'right'), (30, 'middle')):\n    \
             click_at_xy(10, y, button=button); wait(0.5); print(y, button, len(list_tabs()))",
        server.url("/")
    );
    let cell = repl.exec(&code, Duration::from_secs(60)).await;
    assert_eq!(
        cell.output,
        "[The page tried to open ftp://nobody.invalid/ in another app; browser-use stopped it]\n\
         10 middle 1\n10 right 1\n30 middle 2\n"
    );
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_raw_new_tab_does_not_wait_for_its_server() -> Result<()> {
    // Chrome gets a connection and no answer.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let code = format!(
        "import time; js('1'); began = time.time()\n\
         cdp('Target.createTarget', url='http://{}/')\nprint(time.time() - began < 5, len(list_tabs()))",
        silent.local_addr()?
    );
    let cell = repl.exec(&code, Duration::from_secs(60)).await;
    assert_eq!(cell.output, "True 2\n");
    actor.shutdown().await?;
    Ok(())
}

/// Somebody else's browser and their own tab: nothing is stopped, but the cell is told.
#[tokio::test]
async fn a_cell_hears_that_chrome_was_asked_to_open_another_app() -> Result<()> {
    let server = server().await;
    let profile = std::env::temp_dir().join(format!("bu-repl-app-links-{}", std::process::id()));
    std::env::set_var("BROWSER_USE_USER_DATA_DIR", &profile);
    let person = ActorHandle::spawn();
    let address = person.debug_target(true).await;
    std::env::remove_var("BROWSER_USE_USER_DATA_DIR");
    person.navigate(server.url("/link"), false).await?;
    std::env::set_var("BROWSER_USE_CDP_URL", address?.websocket_url);
    let actor = ActorHandle::spawn();
    let attached = actor.debug_target(true).await;
    std::env::remove_var("BROWSER_USE_CDP_URL");
    attached?;

    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let cell = repl
        .exec("click_at_xy(10, 50); wait(0.5)", Duration::from_secs(30))
        .await;
    assert!(!cell.failed, "{}", cell.output);
    assert!(
        cell.notices[0].starts_with(
            "[The page asked Chrome to open ftp://nobody.invalid/ in another app. If Chrome shows a prompt"
        ),
        "{:?}",
        cell.notices
    );
    let quiet = repl
        .exec("wait(0.1); js('1')", Duration::from_secs(30))
        .await;
    assert!(quiet.notices.is_empty(), "told once: {:?}", quiet.notices);
    actor.shutdown().await?;
    person.shutdown().await?;
    std::fs::remove_dir_all(profile)?;
    Ok(())
}
