//! Cells and the browser_* tools taking turns on one browser, and what the browser saves for both.

use std::{path::PathBuf, time::Instant};

use super::{
    data_url,
    page_events::{all_text, quick, serve},
    text_content, BrowserUseMcpServer,
};
use crate::exec::tests::server as server_with_budget;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::Duration,
};

async fn cell(server: &BrowserUseMcpServer, code: &str) -> anyhow::Result<String> {
    Ok(all_text(
        &quick(server, "browser_exec", json!({ "code": code })).await?,
    ))
}

async fn title(server: &BrowserUseMcpServer) -> anyhow::Result<Value> {
    let state = quick(server, "browser_get_state", json!({})).await?;
    Ok(state.structured_content.expect("structured state")["title"].take())
}

#[tokio::test]
async fn an_index_never_moves_to_another_element() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let page = "<title>-</title><button id=x>Cookie banner</button>\
        <button onclick=\"document.title='saved'\">Save</button>\
        <button onclick=\"document.title='deleted'\">Delete</button>";
    quick(&server, "browser_navigate", json!({"url": data_url(page)})).await?;
    quick(&server, "browser_get_state", json!({})).await?;
    let click = |index: usize| quick(&server, "browser_click", json!({ "index": index }));
    let shown = || async { cell(&server, "print(js('document.title'))").await };

    // A cell takes one element away and another one comes first.
    cell(&server, "js('x.remove()')").await?;
    assert_eq!(text_content(&click(1).await?), "Clicked element 1");
    assert_eq!(shown().await?, "saved\n");
    let gone = click(0).await?;
    assert_eq!(gone.is_error, Some(true));
    assert!(
        text_content(&gone).contains("call browser_get_state again"),
        "{gone:?}"
    );
    cell(
        &server,
        "js(\"document.body.insertAdjacentHTML('afterbegin', '<button onclick=\\\"document.title=1\\\">New</button>')\")",
    )
    .await?;
    // The tools' own clicks do not renumber the page either.
    for (index, expected) in [(2, "deleted\n"), (1, "saved\n")] {
        click(index).await?;
        assert_eq!(shown().await?, expected);
    }
    let unseen = click(7).await?;
    assert!(
        text_content(&unseen).contains("call browser_get_state again"),
        "{unseen:?}"
    );

    // Another tab and back: the first one's numbers still hold.
    let other = "<title>other</title><button onclick=\"document.title='other clicked'\">x</button>";
    cell(
        &server,
        &format!(
            "first = current_tab()['targetId']; new_tab({:?}); wait_for_load()",
            data_url(other)
        ),
    )
    .await?;
    quick(&server, "browser_get_state", json!({})).await?;
    cell(&server, "_ = switch_tab(first)").await?;
    click(2).await?;
    assert_eq!(shown().await?, "deleted\n");

    // A new document has numbers of its own, looked up on demand.
    cell(
        &server,
        &format!("goto_url({:?}); wait_for_load()", data_url(other)),
    )
    .await?;
    click(0).await?;
    assert_eq!(shown().await?, "other clicked\n");
    server.actor().shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn another_tool_takes_over_the_dialogs_of_a_running_cell() -> anyhow::Result<()> {
    let server = server_with_budget(Duration::from_millis(500));
    let page = "<title>-</title><button onclick=\"document.title='ok:'+confirm('Sure?')\">a</button>\
        <button onclick=\"const t=Date.now();while(Date.now()-t<1500);document.title='late:'+confirm('Still sure?')\">b</button>";
    quick(&server, "browser_navigate", json!({"url": data_url(page)})).await?;
    let running = cell(&server, "import time; time.sleep(40)").await?;
    assert!(running.contains("Still running"), "{running}");

    let clicked = all_text(&quick(&server, "browser_click", json!({"index": 0})).await?);
    assert!(
        clicked.contains(r#"[dialog confirm] "Sure?" (accepted)"#),
        "{clicked}"
    );
    assert_eq!(title(&server).await?, "ok:true");

    // One that opened while only the cell was there.
    cell(&server, "js(\"setTimeout(() => { document.title = 'asked:' + confirm('There?') }, 100)\"); time.sleep(40)").await?;
    let opened = async {
        while server.actor().open_dialogs().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), opened).await?;
    let tabs = all_text(&quick(&server, "browser_list_tabs", json!({})).await?);
    assert!(
        tabs.contains("asked:true") || tabs.contains("There?"),
        "{tabs}"
    );
    assert_eq!(title(&server).await?, "asked:true");

    // A cell that starts while the tool is at work does not take them from it.
    let (clicked, _) = tokio::join!(
        quick(&server, "browser_click", json!({"index": 1})),
        async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            cell(&server, "print(1)").await
        }
    );
    let clicked = all_text(&clicked?);
    assert!(clicked.contains("Clicked element 1"), "{clicked}");
    assert_eq!(title(&server).await?, "late:true");
    quick(&server, "browser_close_all", json!({})).await?;
    Ok(())
}

/// A dialog on a page no cell had touched when it opened.
#[tokio::test]
async fn a_cell_names_and_answers_a_dialog_that_opened_before_it_looked() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    // Python can take longer to start than the page takes to ask, and then the server answers.
    cell(&server, "print(1)").await?;
    let page = "<title>-</title><script>setTimeout(() => { document.title = 'hello ' + prompt('Name?', 'Ada') }, 1500)</script>";
    quick(&server, "browser_navigate", json!({"url": data_url(page)})).await?;
    cell(&server, "import time; time.sleep(3)").await?;
    let began = Instant::now();
    let asked = cell(&server, "print(page_info())").await?;
    assert!(asked.contains("'message': 'Name?'"), "{asked}");
    let frozen = cell(&server, "js('1')").await?;
    assert!(
        frozen.contains("A JavaScript prompt is open ('Name?')"),
        "{frozen}"
    );
    let answered = cell(
        &server,
        "_ = cdp('Page.handleJavaScriptDialog', accept=True, promptText='Bob')\nprint(js('document.title'), 'dialog' in page_info())",
    )
    .await?;
    assert_eq!(answered, "hello Bob False\n");
    assert!(
        began.elapsed() < Duration::from_secs(12),
        "{:?}",
        began.elapsed()
    );
    server.actor().shutdown().await?;
    Ok(())
}

/// The popup's page freezes before anything could attach to it, together with its opener.
#[tokio::test]
async fn a_popups_own_dialog_waits_for_the_cells_answer() -> anyhow::Result<()> {
    let base = serve(&[
        (
            "/",
            "",
            "200 OK",
            "<title>Opener</title><button onclick=\"window.open('/popup')\" style='position:fixed;left:0;top:0;width:99px;height:99px'>Open</button>",
        ),
        (
            "/popup",
            "",
            "200 OK",
            "<title>Popup</title><script>document.title = 'said ' + confirm('Go on?')</script>",
        ),
    ])
    .await?;
    let server = BrowserUseMcpServer::new();
    cell(&server, &format!("new_tab({base:?}); wait_for_load()")).await?;
    let opened = cell(&server, "import time; click_at_xy(50, 50); time.sleep(1)").await?;
    let popup = opened
        .split_once("A JavaScript confirm is open in tab ")
        .and_then(|(_, rest)| rest.split_once(r#" ("Go on?")"#))
        .unwrap_or_else(|| panic!("the dialog is not named: {opened}"))
        .0
        .to_owned();

    // Longer than chromiumoxide waits for a page to be set up.
    tokio::time::sleep(Duration::from_secs(33)).await;
    let asked = cell(
        &server,
        &format!("switch_tab({popup:?}); print(page_info())"),
    )
    .await?;
    assert!(asked.contains("'message': 'Go on?'"), "{asked}");
    let answered = cell(
        &server,
        "_ = cdp('Page.handleJavaScriptDialog', accept=False)\nwait_for_load(); print(js('document.title'))",
    )
    .await?;
    assert_eq!(answered, "said false\n");
    assert_eq!(title(&server).await?, "said false", "the tools followed");

    // The same with a tool coming next instead of an answer.
    cell(&server, "switch_tab(next(t for t in list_tabs() if t['title'] == 'Opener')); click_at_xy(50, 50); time.sleep(1)").await?;
    let state = all_text(&quick(&server, "browser_get_state", json!({})).await?);
    assert!(
        state.contains("Opener") && state.contains(r#"Go on?"#),
        "{state}"
    );
    server.actor().shutdown().await?;
    Ok(())
}

/// Serves a page with links to `/1` and `/2`, two files of one name, and `/slow`.
async fn file_server() -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 4096];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&request[..read]).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("/");
                let (name, body) = match path {
                    "/1" => ("export-bu-test.csv", "version 1"),
                    "/2" => ("export-bu-test.csv", "version 2"),
                    "/slow" => ("slow-bu-test.csv", "late"),
                    _ => ("", "<a href=/1>1</a> <a href=/2>2</a> <a href=/slow>3</a>"),
                };
                let kind = match name {
                    "" => "text/html".to_owned(),
                    name => {
                        format!("text/csv\r\nContent-Disposition: attachment; filename=\"{name}\"")
                    }
                };
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes()).await;
                if path == "/slow" {
                    let _ = stream.write_all(&body.as_bytes()[..1]).await;
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    let _ = stream.write_all(&body.as_bytes()[1..]).await;
                } else {
                    let _ = stream.write_all(body.as_bytes()).await;
                }
            });
        }
    });
    Ok(base)
}

#[tokio::test]
async fn downloads_go_to_a_private_directory_whichever_tool_started_them() -> anyhow::Result<()> {
    let base = file_server().await?;
    let server = BrowserUseMcpServer::new();
    quick(&server, "browser_navigate", json!({ "url": base })).await?;
    // What the replies say until `wanted` is in one of them.
    let told = |first: String, wanted: &'static str| {
        let server = &server;
        async move {
            let mut text = first;
            for _ in 0..40 {
                if text.contains(wanted) {
                    return Ok(text);
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
                text += &all_text(&quick(server, "browser_list_tabs", json!({})).await?);
            }
            anyhow::bail!("no {wanted:?} in {text}")
        }
    };
    let saved = |text: &str| -> PathBuf {
        let (_, path) = text.split_once("[download saved: ").expect("a saved file");
        path.split_once(']').expect("the end of the line").0.into()
    };

    let mut files = Vec::new();
    for (index, content) in [(0, "version 1"), (1, "version 2")] {
        let clicked = quick(&server, "browser_click", json!({ "index": index })).await?;
        let path = saved(&told(all_text(&clicked), "[download saved: ").await?);
        assert_eq!(std::fs::read_to_string(&path)?, content);
        files.push(path);
    }
    let dir = files[0].parent().unwrap().to_owned();
    assert_eq!(files[0], dir.join("export-bu-test.csv"));
    assert_eq!(files[1], dir.join("export-bu-test (1).csv"));
    assert!(dir.starts_with(std::env::temp_dir()), "{dir:?}");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);

    // One that takes a while: running first, then its file.
    let clicked = all_text(&quick(&server, "browser_click", json!({"index": 2})).await?);
    let running = told(clicked, "[download still running: slow-bu-test.csv").await?;
    assert!(!running.contains("download saved"), "{running}");
    let done = told(String::new(), "[download saved: ").await?;
    assert!(!done.contains("still running"), "said once: {done}");
    assert_eq!(std::fs::read_to_string(saved(&done))?, "late");

    // The same directory when a cell starts it.
    let clicked = cell(
        &server,
        "import time; js(\"document.querySelector('a').click()\"); time.sleep(1)",
    )
    .await?;
    assert_eq!(saved(&clicked), dir.join("export-bu-test (2).csv"));
    quick(&server, "browser_close_all", json!({})).await?;
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn a_replaced_browser_is_reported_once() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    cell(
        &server,
        "kept = 7; new_tab('data:text/html,<title>before</title>')",
    )
    .await?;
    cell(
        &server,
        "import time\ntry: cdp('Browser.close')\nexcept ConnectionError: pass\ntime.sleep(1)",
    )
    .await?;
    let next = cell(&server, "print(kept, 'url' in page_info())").await?;
    assert_eq!(
        next,
        "7 True\n\n[The earlier browser ended and a new one is in use: its tabs, logins and page state are gone. Python variables are kept.]"
    );

    // Cells that never saw the browser that ended still hear of it.
    let server = BrowserUseMcpServer::new();
    quick(
        &server,
        "browser_navigate",
        json!({"url": "data:text/html,<title>a</title>"}),
    )
    .await?;
    let other = bu_repl::Repl::new(server.actor(), bu_repl::Mode::Mcp);
    other
        .exec(
            "import time\ntry: cdp('Browser.close')\nexcept ConnectionError: pass\ntime.sleep(1)",
            Duration::from_secs(20),
        )
        .await;
    other.close().await;
    let next = cell(&server, "print('url' in page_info())").await?;
    assert_eq!(next.matches("browser connection lost").count(), 1, "{next}");
    server.actor().shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_service_worker_starts_after_a_cell_has_used_the_browser() -> anyhow::Result<()> {
    let base = serve(&[
        ("/", "", "200 OK", "<title>starting</title><script>navigator.serviceWorker.register('/worker.js'); navigator.serviceWorker.ready.then(() => document.title = 'ready')</script>"),
        ("/worker.js", "", "200 OK", "onfetch = () => {}"),
    ])
    .await?;
    let server = BrowserUseMcpServer::new();
    let code = format!(
        "js('1'); goto_url({base:?}); wait_for_load(); wait(1.5); print(page_info()['title'])"
    );
    let told = cell(&server, &code).await?;
    assert!(told.contains("ready"), "{told}");
    Ok(())
}
