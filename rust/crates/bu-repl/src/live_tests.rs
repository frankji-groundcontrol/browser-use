//! Cells against a real headless Chromium.

use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use bu_actor::{ActorHandle, BrowserUrlPolicy};

use crate::{
    test_server::{answer, html, redirect, Server},
    CellOutcome, Mode, Repl,
};

async fn run(repl: &Repl, code: &str) -> CellOutcome {
    repl.exec(code, Duration::from_secs(60)).await
}

/// The output of a cell that must succeed.
async fn ok(repl: &Repl, code: &str) -> String {
    let outcome = run(repl, code).await;
    assert!(!outcome.failed && !outcome.still_running, "{outcome:?}");
    outcome.output
}

fn allow(domain: &str) -> BrowserUrlPolicy {
    BrowserUrlPolicy {
        allowed_domains: vec![domain.into()],
        ..Default::default()
    }
}

#[tokio::test]
async fn cells_and_browser_tools_drive_one_tab() -> Result<()> {
    let launches = Arc::new(AtomicUsize::new(0));
    let actor = ActorHandle::spawn_with_launch_counter(launches.clone());
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    assert_eq!(ok(&repl, "print(1)").await, "1\n");
    assert_eq!(
        launches.load(Ordering::SeqCst),
        0,
        "print() needs no browser"
    );

    let first = run(
        &repl,
        "tab = new_tab('data:text/html,<title>T</title><button>go</button>')\nprint(len(list_tabs()), page_info()['title'])",
    )
    .await;
    // The blank tab the browser started with is reused.
    let lines: Vec<_> = first.output.lines().collect();
    assert!(lines[0].starts_with("new_tab: ") && lines[0].ends_with("<button>go</button>"));
    assert_eq!(lines[1], "1 T");
    assert_eq!(
        first.notices,
        ["Browser: this server's own Chromium on a temp profile, not your Chrome."]
    );
    let state = actor.get_state(false).await?;
    assert_eq!(state.page.title, "T");
    let button = state.elements[0].index;

    // The element behind an index the caller still holds is gone: no other one takes its place.
    let changed = run(
        &repl,
        "js(\"document.body.innerHTML = '<button onclick=\\\"document.title=1\\\">new</button>'\")",
    )
    .await;
    assert!(
        changed.notices.is_empty(),
        "the note is shown once: {changed:?}"
    );
    let gone = actor.click(button, false).await.unwrap_err().to_string();
    assert!(gone.contains("call browser_get_state again"), "{gone}");
    let button = actor.get_state(false).await?.elements[0].index;
    actor.click(button, false).await?;
    assert_eq!(ok(&repl, "print(js('document.title'))").await, "1\n");

    // A tab opened by either side is the other's current tab.
    actor
        .navigate("data:text/html,<title>Second</title>".into(), true)
        .await?;
    assert_eq!(ok(&repl, "print(page_info()['title'])").await, "Second\n");
    ok(&repl, "_ = switch_tab(tab)").await;
    assert_eq!(actor.page_state().await?.title, "1");
    ok(
        &repl,
        "third = new_tab('data:text/html,<title>Third</title>'); wait_for_load()",
    )
    .await;
    assert_eq!(actor.page_state().await?.title, "Third");
    ok(&repl, "_ = close_tab()").await;
    assert_ne!(actor.page_state().await?.title, "Third");
    assert_eq!(launches.load(Ordering::SeqCst), 1);

    repl.close().await;
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn pages_opened_in_a_row_each_get_a_tab() -> Result<()> {
    let server = Server::start(|path| Some(html(format!("<title>{path}</title>")))).await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Agent);
    let code = format!(
        "base = {:?}\ntabs = [new_tab(base + p) for p in ('/a', '/b')]\n_ = goto_url(base + '/c')\ntabs.append(new_tab(base + '/d')); wait_for_load(); wait(0.3)\n(len(set(tabs)), sorted(t['title'] for t in list_tabs()))",
        server.url("")
    );
    assert_eq!(ok(&repl, &code).await, "(3, ['/a', '/c', '/d'])\n");
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn navigation_returns_at_commit_and_page_info_waits() -> Result<()> {
    let page = "<title>late body</title><p style='height:3000px'>x</p>";
    let server = Server::start(move |_| Some(html(page).after(Duration::from_millis(500)))).await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let code = format!(
        "new_tab({:?}); p = page_info()\nprint(p['title'], p['ph'] >= 3000, wait_for_load())\nprint(goto_url('http://127.0.0.1:1/')['errorText'])",
        server.url("/")
    );
    let output = ok(&repl, &code).await;
    assert!(
        output.ends_with("\nlate body True True\nnet::ERR_CONNECTION_REFUSED\n")
            || output.ends_with("\nlate body True True\nnet::ERR_UNSAFE_PORT\n"),
        "{output}"
    );
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn input_helpers_act_like_a_person() -> Result<()> {
    let page = "<body style='margin:0;height:4000px'><input id=i value=old style='width:200px;height:40px'><button id=b disabled style='position:absolute;top:60px;left:0;width:100px;height:40px'>go</button><script>i.onkeyup=()=>{b.disabled=!i.value};b.ondblclick=()=>{document.title='double'};keys=[];i.addEventListener('keydown',e=>keys.push([e.key,e.code,e.keyCode]));i.onchange=()=>keys.push('change')</script>";
    let server = Server::start(move |_| Some(html(page))).await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Agent);
    let code = format!("_ = new_tab({:?}); wait_for_load()", server.url("/"));
    assert_eq!(ok(&repl, &code).await, "True\n");
    let filled = ok(
        &repl,
        "fill_input('#i', 'né.')\nprint(js('i.value'), js('b.disabled'), js('keys')[1:])",
    )
    .await;
    assert_eq!(
        filled,
        "né. False [['Backspace', 'Backspace', 8], ['n', 'KeyN', 78], ['é', '', 0], ['.', 'Period', 190], 'change']\n"
    );
    let synthetic = ok(
        &repl,
        "dispatch_key('#i', 'Enter', 'keydown'); dispatch_key('#none')\njs('keys.at(-1)')",
    )
    .await;
    assert_eq!(synthetic, "['Enter', 'Enter', 13]\n");
    let acted = ok(
        &repl,
        "click_at_xy(20, 80, clicks=2)\nclick_at_xy(20, 20); type_text(' 日本'); press_key('a')\nscroll(300, 300, dy=600); wait(0.5)\nprint(js('document.title'), js('i.value'), js('scrollY > 0'), js('document.visibilityState'), len(list_tabs()))",
    )
    .await;
    assert_eq!(acted, "double né 日本a. True visible 1\n");
    let missing = run(&repl, "fill_input('#none', 'x')").await;
    assert!(missing.failed);
    assert!(
        missing
            .output
            .ends_with("RuntimeError: fill_input: element not found: '#none'"),
        "{}",
        missing.output
    );
    let waits = ok(
        &repl,
        "_ = js(\"setTimeout(()=>{document.body.insertAdjacentHTML('beforeend','<div id=late style=\\\"opacity:0\\\">x</div>')},600)\")\n(wait_for_element('#late', timeout=5), wait_for_element('#late', timeout=1, visible=True), wait_for_element('#i', timeout=0))",
    )
    .await;
    assert_eq!(waits, "(True, False, False)\n");
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn an_open_dialog_is_named_within_seconds() -> Result<()> {
    let page = "<body style='margin:0'><button style='width:100px;height:40px' onclick=\"document.title='ok:'+confirm('Delete?')\">x</button>";
    let server = Server::start(move |path| {
        Some(match path {
            "/leave" => html("<button style='width:100px;height:40px'>x</button><script>onbeforeunload=e=>{e.preventDefault();return 1}</script>"),
            "/alert" => html("<script>alert('hi')</script><title>after</title>")
                .after(Duration::from_millis(500)),
            _ => html(page),
        })
    })
    .await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    ok(
        &repl,
        &format!(
            "base = {:?}; new_tab(base + '/'); wait_for_load()",
            server.url("")
        ),
    )
    .await;

    // A call that opens the dialog fails at once; the click completes when it is answered.
    let began = Instant::now();
    let clicked = run(&repl, "click_at_xy(20, 20)").await;
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "{:?}",
        began.elapsed()
    );
    assert!(clicked.failed);
    assert!(clicked.output.contains("RuntimeError: A JavaScript confirm is open ('Delete?'): the page is frozen until it is handled."), "{}", clicked.output);
    assert_eq!(
        ok(&repl, "print(page_info()['dialog']['message'])").await,
        "Delete?\n"
    );
    let answered = ok(
        &repl,
        "_ = cdp('Page.handleJavaScriptDialog', accept=True)\nprint(js('document.title'))",
    )
    .await;
    assert_eq!(answered, "ok:true\n");

    // One that opened earlier is blamed after two seconds.
    ok(
        &repl,
        "js(\"setTimeout(()=>confirm('Leave?'),0)\"); wait(0.3)",
    )
    .await;
    let began = Instant::now();
    let frozen = run(&repl, "js('1')").await;
    let took = began.elapsed();
    assert!(
        took > Duration::from_secs(1) && took < Duration::from_secs(6),
        "{took:?}"
    );
    assert!(
        frozen.output.contains("confirm is open ('Leave?')"),
        "{}",
        frozen.output
    );
    ok(&repl, "cdp('Page.handleJavaScriptDialog', accept=False)").await;
    assert_eq!(ok(&repl, "print(js('1'))").await, "1\n");

    // A page that asks while it loads, and one that asks before it goes.
    let asked = ok(&repl, "goto_url(base + '/alert'); print(page_info())").await;
    assert!(
        asked.contains("'dialog'") && asked.contains("'hi'"),
        "{asked}"
    );
    ok(&repl, "cdp('Page.handleJavaScriptDialog', accept=True); goto_url(base + '/leave'); wait_for_load(); click_at_xy(20, 20)").await;
    let began = Instant::now();
    let held = run(&repl, "goto_url(base + '/')").await;
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(
        held.output.contains("A JavaScript beforeunload is open"),
        "{}",
        held.output
    );
    ok(
        &repl,
        "cdp('Page.handleJavaScriptDialog', accept=True); wait_for_element('button')",
    )
    .await;
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_closed_tab_is_reported_once_and_never_swapped_silently() -> Result<()> {
    let server = Server::start(|path| Some(html(format!("<title>{path}</title>")))).await;
    let actor = ActorHandle::spawn();
    // Tabs the REPL never touched are not its to close.
    actor.navigate(server.url("/theirs"), true).await?;
    actor.navigate(server.url("/start"), true).await?;
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let code = format!(
        "base = {:?}\ntheirs = next(t for t in list_tabs() if t['url'].endswith('/theirs'))\nprint(theirs['owner'], current_tab()['title'])\ntry: close_tab(theirs)\nexcept RuntimeError as e: print('not yours' in str(e))\ntry: switch_tab({{**theirs, 'url': base + '/old'}})\nexcept RuntimeError as e: print(str(e).split(':')[0])\ntry: switch_tab('nope')\nexcept RuntimeError as e: print(str(e).split(':')[0])",
        server.url("")
    );
    assert_eq!(
        ok(&repl, &code).await,
        "None /start\nTrue\ntab-changed\ntab-closed\n"
    );

    ok(
        &repl,
        "new_tab(base + '/a'); wait_for_load(); js(\"void window.open('/popup')\"); wait(0.5)",
    )
    .await;
    let popup = ok(&repl, "print(current_tab()['title'], [t['owner'] for t in list_tabs() if t['url'].endswith('/popup')])").await;
    assert_eq!(popup, "/a ['you']\n", "a popup is held but not current");

    // Closed behind the REPL's back, between two cells.
    ok(
        &repl,
        "cdp('Target.closeTarget', targetId=current_tab()['targetId']); wait(0.3)",
    )
    .await;
    let gone = run(&repl, "js('1')").await;
    assert!(gone.failed);
    assert!(
        gone.output.contains("RuntimeError: tab-closed: your tab ")
            && gone.output.contains("/a was closed. Nothing was sent."),
        "{}",
        gone.output
    );
    let fresh = ok(&repl, "print(current_tab()['url'])").await;
    assert_eq!(
        fresh, "about:blank\n",
        "a new tab of its own, not somebody else's"
    );
    assert_eq!(actor.page_state().await?.url, "about:blank");
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn frames_uploads_and_network_idle() -> Result<()> {
    let server = Server::start(|path| {
        Some(match path {
            "/frame" => html("<title>frame</title><p id=x>inside</p>"),
            "/upload" => html("<div id=h></div><iframe srcdoc='<input id=inner type=file>'></iframe><script>h.attachShadow({mode:'open'}).innerHTML='<input id=shadow type=file multiple>'</script>"),
            "/slow" => html("done").after(Duration::from_millis(1500)),
            _ if path.starts_with("/top") => {
                let port = path.rsplit('/').next().unwrap();
                html(format!("<title>top</title><iframe src='http://localhost:{port}/frame'></iframe>"))
            }
            _ => return None,
        })
    })
    .await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let top = server.url(&format!("/top/{}", server.port));
    let code = format!(
        "base = {:?}\nnew_tab({top:?}); wait_for_load(); print(wait_for_network_idle(timeout=8))\nframe = iframe_target('localhost')\n# headless shell keeps cross-site iframes in process\nif not any(t['type'] == 'iframe' for t in cdp('Target.getTargets')['targetInfos']): print('in process', frame)\nelse: print(js('document.title', target_id=frame), js('x.textContent', target_id=frame), js('document.title'), iframe_target('nowhere'))\nother = new_tab(base + '/frame'); wait_for_load(); print(iframe_target('localhost'))",
        server.url("")
    );
    let output = ok(&repl, &code).await;
    let lines: Vec<_> = output
        .lines()
        .filter(|line| !line.starts_with("new_tab"))
        .collect();
    let frame = lines[1];
    assert!(
        matches!(frame, "frame inside top None" | "in process None"),
        "{output}"
    );
    assert_eq!((lines[0], lines[2]), ("True", "None"));

    let idle = ok(&repl, "import threading\njs(\"fetch('/slow').then(()=>{document.title='fetched'})\")\nprint(wait_for_network_idle(timeout=8), js('document.title'))\nprint(any(e['method'].startswith('Network.') for e in drain_events()))").await;
    assert_eq!(idle, "True fetched\nFalse\n");

    let dir = std::env::temp_dir();
    let big = dir.join(format!("bu-repl-upload-{}.bin", std::process::id()));
    std::fs::write(&big, vec![7_u8; 1_000_003])?;
    let code = format!(
        "import __main__ as worker, hashlib, os.path\nbig = {big:?}\ngoto_url(base + '/upload'); wait_for_load(); wait(0.3)\nprint(upload_file('#shadow', [big, os.path.relpath(big)]), upload_file('#inner', big))\nread = \"\"\"(async()=>{{const f=document.querySelector('iframe').contentDocument.querySelector('#inner').files[0];const d=await crypto.subtle?.digest('SHA-256',await f.arrayBuffer());return [f.name,f.size,[...new Uint8Array(d)].map(b=>b.toString(16).padStart(2,'0')).join('')]}})()\"\"\"\nplain = js(read)\nnode = cdp('Runtime.evaluate', expression=worker._FIND % '\"#inner\"')['result']['objectId']\nprint(worker._set_files(None, node, big, through_page=True), js(read) == plain, plain[1], plain[2] == hashlib.sha256(open(big,'rb').read()).hexdigest(), js(\"Object.keys(window).filter(k=>k.startsWith('__buUpload')).length\"))\ntry: upload_file('#inner', '/nonexistent')\nexcept FileNotFoundError as e: print(e)\ntry: upload_file('#none', big)\nexcept RuntimeError as e: print(e)\ntry: upload_file('#h', big)\nexcept RuntimeError as e: print(e)"
    );
    assert_eq!(
        ok(&repl, &code).await,
        "2 1\n1 True 1000003 True 0\nupload_file: '/nonexistent' is not a file (/nonexistent)\nno element for #none\nupload_file: this element is not a file input\n"
    );
    std::fs::remove_file(big)?;
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn idle_does_not_wait_for_requests_of_the_page_before() -> Result<()> {
    let server = Server::start(|path| {
        Some(match path {
            "/busy" => html("<title>busy</title><script>fetch('/never')</script>"),
            "/never" => html("done").after(Duration::from_secs(60)),
            "/next" => html("<title>next</title>"),
            _ => return None,
        })
    })
    .await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    // Another site gets another process, and Chrome says nothing of what the old one had in flight.
    let code = format!(
        "new_tab({:?}); wait_for_load(); goto_url({:?}); wait_for_load(); print(js('document.title'), wait_for_network_idle(timeout=5))",
        server.url("/busy"),
        server.other_site("/next"),
    );
    let output = ok(&repl, &code).await;
    assert!(output.ends_with("\nnext True\n"), "{output}");
    actor.shutdown().await?;
    Ok(())
}

fn png_size(path: &str) -> (u32, u32) {
    let data = std::fs::read(path).unwrap();
    assert_eq!(&data[..4], b"\x89PNG");
    let at = |from: usize| u32::from_be_bytes(data[from..from + 4].try_into().unwrap());
    (at(16), at(20))
}

#[tokio::test]
async fn screenshots_stay_within_what_a_model_accepts() -> Result<()> {
    let page = "<body style='margin:0'><div style='height:5000px;background:red'></div><div style='height:5000px;background:blue'></div>";
    let server = Server::start(move |_| Some(html(page))).await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Agent);
    ok(
        &repl,
        &format!("_ = new_tab({:?}); wait_for_load()", server.url("/")),
    )
    .await;

    let shot = run(&repl, "screenshot(full=True)").await;
    let path = shot.output.trim();
    assert!(path.ends_with(".jpg") && shot.images.len() == 1);
    assert_eq!(std::fs::read(path)?, shot.images[0]);
    let size = ok(
        &repl,
        "import __main__ as w; w._image_size(open(screenshot(full=True),'rb').read())",
    )
    .await;
    let (width, height) = size
        .trim()
        .trim_matches(['(', ')'])
        .split_once(", ")
        .unwrap();
    assert!(
        height.parse::<u32>()? <= 2048 && width.parse::<u32>()? > 100,
        "{size}"
    );

    let viewport = ok(&repl, "capture_screenshot()").await;
    let (width, height) = png_size(viewport.trim());
    let small = ok(&repl, "js('scrollTo(0, 6000)'); wait(0.2); capture_screenshot('/tmp/bu-repl-small.png', max_dim=300)").await;
    let (w, h) = png_size(small.trim());
    assert!(w.max(h) <= 300 && w.max(h) > 290, "{w}x{h}");
    assert!((f64::from(w) / f64::from(h) - f64::from(width) / f64::from(height)).abs() < 0.02);
    // The scrolled part, not the top of the page: read back a pixel in the browser.
    let pixel = ok(&repl, "import base64\nurl = 'data:image/png;base64,' + base64.b64encode(open('/tmp/bu-repl-small.png','rb').read()).decode()\njs('(async()=>{const i=new Image();i.src=' + json.dumps(url) + ';await i.decode();const c=document.createElement(\"canvas\").getContext(\"2d\");c.drawImage(i,0,0);return [...c.getImageData(5,5,1,1).data]})()')").await;
    assert_eq!(pixel, "[0, 0, 255, 255]\n");
    std::fs::remove_file("/tmp/bu-repl-small.png")?;

    let many = run(&repl, "for _ in range(5): _ = cdp('Page.captureScreenshot', format='png')\nopen('/tmp/bu-repl-note.txt','w').write('x') and show_image('/tmp/bu-repl-note.txt')").await;
    assert_eq!(many.images.len(), 4);
    assert_eq!(
        many.output,
        "[image dropped: 4 per call max]\n[image dropped: 4 per call max]\nFalse\n"
    );
    let text = run(&repl, "show_image('/tmp/bu-repl-note.txt')").await;
    assert_eq!(
        text.output,
        "[image dropped: not a PNG, JPEG or WebP image]\nFalse\n"
    );
    std::fs::remove_file("/tmp/bu-repl-note.txt")?;

    // browser_exec returns text only: browser_screenshot is the tool for images.
    let mcp = Repl::new(actor.clone(), Mode::Mcp);
    let text = run(&mcp, "print(capture_screenshot())").await;
    assert!(
        text.images.is_empty() && text.output.ends_with("shot.png\n"),
        "{text:?}"
    );
    actor.shutdown().await?;
    Ok(())
}

/// The path in the one `[download saved: ...]` line of a reply.
fn saved(text: &str) -> std::path::PathBuf {
    let mut paths = text
        .lines()
        .filter_map(|line| line.strip_prefix("[download saved: ")?.strip_suffix(']'));
    let path = paths
        .next()
        .unwrap_or_else(|| panic!("no file named: {text}"));
    assert_eq!(paths.next(), None, "{text}");
    path.into()
}

#[tokio::test]
async fn downloads_are_named_announced_and_never_overwritten() -> Result<()> {
    let server = Server::start(|path| {
        Some(match path {
            "/file" => answer("200 OK", "Content-Type: text/plain\r\nContent-Disposition: attachment; filename=\"invoice.txt\"", "total"),
            _ => html("<a id=a href=/file>get</a>"),
        })
    })
    .await;
    let actor = ActorHandle::spawn();
    let get = format!(
        "_ = new_tab({:?}); wait_for_load(); js('a.click()'); wait(1)",
        server.url("/")
    );
    let cells = Repl::new(actor.clone(), Mode::Mcp);
    let first = saved(&run(&cells, &get).await.notices.join("\n"));
    assert!(first.ends_with("invoice.txt"), "{first:?}");
    assert_eq!(std::fs::read_to_string(&first)?, "total");

    // An agent run has a connection of its own, and the files it gets are in its workspace too.
    let agent = Repl::new(actor.clone(), Mode::Agent);
    let second = saved(&ok(&agent, &get).await);
    assert_eq!(second, first.with_file_name("invoice (1).txt"));
    let listed = ok(
        &agent,
        "[(d['name'], d['size'], open('downloads/' + d['name']).read()) for d in downloads()]",
    )
    .await;
    assert_eq!(
        listed, "[('invoice (1).txt', 5, 'total')]\n",
        "announced once, and without the files from before"
    );
    let refused = run(
        &agent,
        "cdp('Browser.setDownloadBehavior', behavior='default')",
    )
    .await;
    assert!(refused.failed, "{refused:?}");
    let workspace = agent.workspace()?;
    agent.close().await;
    assert!(workspace.join("downloads/invoice (1).txt").is_file());

    // Its end must not send later files to the user's own folder.
    let third = saved(
        &run(&cells, "js('a.click()'); wait(1)")
            .await
            .notices
            .join("\n"),
    );
    assert_eq!(third, first.with_file_name("invoice (2).txt"));
    assert!(third.is_file());

    cells.close().await;
    actor.shutdown().await?;
    std::fs::remove_dir_all(workspace)?;
    std::fs::remove_dir_all(first.parent().unwrap())?;
    Ok(())
}

#[tokio::test]
async fn the_url_policy_holds_for_every_way_out_of_a_cell() -> Result<()> {
    let blocked = Server::start(|_| Some(html("<title>secret</title>"))).await;
    let target = blocked.url("/secret");
    let to = target.clone();
    let open = Server::start(move |path| {
        Some(match path {
            "/hop" => redirect(&to),
            _ => html("<title>open</title>"),
        })
    })
    .await;
    let actor = ActorHandle::spawn();
    actor.set_policy(allow("localhost")).await?;
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let code = format!(
        "bad = {target:?}\ndef refused(f, *a, **k):\n    try: print('ran', f(*a, **k))\n    except PermissionError as e: print(e)\nrefused(new_tab, bad)\nnew_tab({:?}); wait_for_load()\nrefused(goto_url, bad); refused(cdp, 'Page.navigate', url=bad); refused(cdp, 'Target.createTarget', url=bad); refused(http_get, bad); refused(cdp, 'Network.loadNetworkResource', url=bad, options={{'disableCache': False, 'includeCredentials': True}})\nfor way in ('exposeDevToolsProtocol', 'sendMessageToTarget'): refused(cdp, 'Target.' + way)\nprint(page_info()['title'], len(list_tabs()))",
        open.other_site("/")
    );
    let output = ok(&repl, &code).await;
    let refusal = "blocked: 127.0.0.1 is not in allowed_domains (localhost)";
    let way = |name| format!("Target.{name} is not available while domain rules are in force");
    let (exposed, wrapped) = (way("exposeDevToolsProtocol"), way("sendMessageToTarget"));
    let lines: Vec<_> = output
        .lines()
        .filter(|line| !line.starts_with("new_tab"))
        .collect();
    assert_eq!(
        lines,
        [refusal, refusal, refusal, refusal, refusal, refusal, &exposed, &wrapped, "open 1"]
    );
    assert!(blocked.requests().is_empty());

    // The browser asks nobody for a page from its back/forward cache: refused to later commands,
    // then reset. The cell waits until it is there.
    let start = open.other_site("/");
    actor.set_policy(BrowserUrlPolicy::default()).await?;
    let visit = format!("goto_url(bad); wait_for_load(); goto_url({start:?}); wait_for_load()");
    ok(&repl, &visit).await;
    actor.set_policy(allow("localhost")).await?;
    let swept = run(
        &repl,
        "drain_events(); js('setTimeout(() => history.back(), 300)')\nwhile not any(e['method'] == 'Page.frameNavigated' for e in drain_events()): wait(0.1)",
    )
    .await;
    assert!(
        swept.notices[0].starts_with(&format!("[{refusal}. Tab ")),
        "{swept:?}"
    );
    assert!(swept.notices[0].ends_with("browser-use navigated that tab to about:blank]"));
    assert_eq!(actor.page_state().await?.url, "about:blank");
    // A redirect never gets there, whatever the tab showed before and whatever the cell does next.
    let hop = open.other_site("/hop");
    let visits = blocked.requests().len();
    for code in [
        format!("goto_url({hop:?}); print(js('document.title'))"),
        format!("goto_url({hop:?})"),
        format!(
            "goto_url({start:?}); wait_for_load(); goto_url({hop:?}); print(js('document.title'))"
        ),
        format!("goto_url({start:?}); wait_for_load(); goto_url({hop:?})"),
        format!("new_tab({hop:?}); print(js('document.title'))"),
        format!("switch_tab(cdp('Target.createTarget', url={hop:?})['targetId']); print(js('document.title'))"),
    ] {
        for _ in 0..3 {
            let hop = run(&repl, &code).await;
            let shown = hop.output.lines().any(|line| line == "secret");
            assert!(!shown, "{code}: {}", hop.output);
            let said = format!("{} {}", hop.output, hop.notices.join(" "));
            let refused = format!("{refusal}. The browser did not load {target}");
            assert_eq!(said.matches(&refused).count(), 1, "{code}: {said}");
        }
    }
    assert_eq!(blocked.requests().len(), visits);

    // The policy in force now, not the one the cell started with.
    actor.set_policy(BrowserUrlPolicy::default()).await?;
    ok(&repl, "goto_url(bad); wait_for_load()").await;
    assert_eq!(actor.page_state().await?.title, "secret");
    actor.shutdown().await?;
    Ok(())
}

/// The actor used to judge the tab by the page it had just left.
#[tokio::test]
async fn a_tab_reset_after_a_cell_is_open_to_the_next_tool() -> Result<()> {
    let blocked = Server::start(|_| Some(html("<title>secret</title>"))).await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let visit = format!("goto_url({:?}); wait_for_load()", blocked.url("/"));
    ok(&repl, &visit).await;
    actor.set_policy(allow("localhost")).await?;
    let swept = run(&repl, "_ = list_tabs()").await;
    assert!(
        swept.notices[0].ends_with("navigated that tab to about:blank]"),
        "{swept:?}"
    );
    assert_eq!(actor.page_state().await?.url, "about:blank");
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn visited_pages_leave_out_what_the_policy_hides() -> Result<()> {
    let server = Server::start(|_| Some(html("<title>page</title>"))).await;
    let actor = ActorHandle::spawn();
    actor.set_policy(allow("localhost")).await?;
    let repl = Repl::new(actor.clone(), Mode::Agent);
    let (one, two) = (server.other_site("/1"), server.other_site("/2"));
    ok(
        &repl,
        &format!("_ = new_tab({one:?}); wait_for_load(); _ = goto_url({two:?}); wait_for_load(); _ = goto_url({one:?}); wait_for_load()"),
    )
    .await;
    let hidden = format!(
        "js('location.href = ' + json.dumps({:?})); wait(1)",
        server.url("/3")
    );
    run(&repl, &hidden).await;
    assert_eq!(repl.visited(), [one, two]);
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_new_browser_is_announced_and_variables_survive() -> Result<()> {
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    ok(
        &repl,
        "kept = 7; new_tab('data:text/html,<title>before</title>')",
    )
    .await;
    // Browser.close from inside a cell: the connection drops while it runs.
    let lost = run(
        &repl,
        "try: cdp('Browser.close')\nexcept ConnectionError: pass\nwait(1)\njs('1')",
    )
    .await;
    assert!(lost.failed);
    assert!(
        lost.output
            .starts_with("BrowserConnectionLost: browser connection lost: "),
        "{}",
        lost.output
    );
    assert_eq!(lost.output.lines().count(), 1);
    let next = run(&repl, "print(kept, 'url' in page_info())").await;
    assert_eq!(next.output, "7 True\n");
    assert_eq!(
        next.notices,
        ["[The earlier browser ended and a new one is in use: its tabs, logins and page state are gone. Python variables are kept.]"]
    );
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn big_messages_and_threads_share_the_connection() -> Result<()> {
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let output = ok(
        &repl,
        "from concurrent.futures import ThreadPoolExecutor\nprint(js('\"' + 'a' * 200_000 + '\"') == 'a' * 200_000, len(js(\"'x'.repeat(20_000_000)\")))\nwith ThreadPoolExecutor(8) as pool: print(list(pool.map(lambda n: js(f'new Promise(r=>setTimeout(()=>r({n}),{(8-n)*20}))'), range(8))))\nprint(js(\"'\\\\ud83d!'\") == '\\ufffd!', len(cdp('Accessibility.getFullAXTree')['nodes']) > 0)\ntry: cdp('Runtime.evaluate', expression='new Promise(()=>{})', awaitPromise=True, _response_timeout=0.5)\nexcept TimeoutError as e: print(e)\ntry: cdp('No.such')\nexcept RuntimeError as e: print(e)",
    )
    .await;
    assert_eq!(
        output,
        "True 20000000\n[0, 1, 2, 3, 4, 5, 6, 7]\nTrue True\nRuntime.evaluate timed out after 0.5s waiting for the browser\n{'code': -32601, 'message': \"'No.such' wasn't found\"}\n"
    );
    actor.shutdown().await?;
    Ok(())
}

/// A TCP relay to a browser, so one of its connections can be cut like a flaky network would.
struct Relay {
    port: u16,
    links: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Relay {
    async fn to(port: u16) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay = Self {
            port: listener.local_addr().unwrap().port(),
            links: Arc::default(),
        };
        let links = relay.links.clone();
        tokio::spawn(async move {
            while let Ok((mut near, _)) = listener.accept().await {
                links.lock().unwrap().push(tokio::spawn(async move {
                    let mut far = tokio::net::TcpStream::connect(("127.0.0.1", port))
                        .await
                        .unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                }));
            }
        });
        relay
    }

    fn cut_newest(&self) {
        self.links.lock().unwrap().last().unwrap().abort();
    }
}

#[tokio::test]
async fn an_attached_browser_keeps_its_own_tabs_and_survives_a_dropped_connection() -> Result<()> {
    let blocked = Server::start(|_| Some(html("<title>bank</title>"))).await;
    let open = Server::start(|_| Some(html("<title>open</title>"))).await;
    // Somebody's browser, with a page the policy will not allow.
    let person = ActorHandle::spawn();
    person.navigate(blocked.url("/"), false).await?;
    person.hold_dialogs(true);
    let address = person.debug_target(true).await?.websocket_url;
    let (host, path) = address
        .strip_prefix("ws://")
        .unwrap()
        .split_once('/')
        .unwrap();
    let relay = Relay::to(host.rsplit(':').next().unwrap().parse()?).await;

    std::env::set_var(
        "BROWSER_USE_CDP_URL",
        format!("ws://127.0.0.1:{}/{path}", relay.port),
    );
    let actor = ActorHandle::spawn();
    actor.debug_target(true).await?;
    std::env::remove_var("BROWSER_USE_CDP_URL");
    actor.set_policy(allow("localhost")).await?;
    let repl = Repl::new(actor.clone(), Mode::Mcp);

    let refused = run(&repl, "kept = 5; js('document.title')").await;
    assert!(refused.failed);
    assert!(
        refused
            .output
            .contains("browser-use did not open that tab and left it as it is"),
        "{}",
        refused.output
    );
    assert_eq!(
        refused.notices.last().unwrap(),
        "Browser: the Chrome at BROWSER_USE_CDP_URL."
    );
    assert_eq!(
        ok(&repl, "print(list_tabs())").await,
        "[]\n",
        "its URL and title stay hidden"
    );
    assert_eq!(person.page_state().await?.title, "bank", "never blanked");

    // A tab of our own is a background one there, and leaving a tab we did not open is fine.
    ok(
        &repl,
        &format!("tab = new_tab({:?}); wait_for_load()", open.other_site("/")),
    )
    .await;
    assert_eq!(person.list_tabs().await?.len(), 2);
    assert_eq!(actor.page_state().await?.title, "open");

    // Its dialogs are ours as well, also between two calls.
    ok(&repl, "js(\"setTimeout(() => alert('ours'), 100)\")").await;
    actor.hold_dialogs(false);
    let mut notices = Vec::new();
    for _ in 0..50 {
        notices.extend(actor.take_notices().await?);
        if !notices.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(notices, [r#"[dialog alert] "ours" (accepted)"#]);

    ok(&repl, "js(\"window.mark = 'state'\")").await;
    relay.cut_newest();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let back = run(
        &repl,
        "print(kept, js('window.mark'), current_tab()['targetId'] == tab)",
    )
    .await;
    assert_eq!(back.output, "5 state True\n");
    assert_eq!(
        back.notices,
        ["[Reconnected to the same browser: check the page state before retrying.]"]
    );

    actor.shutdown().await?;
    assert_eq!(person.page_state().await?.title, "bank", "still running");
    person.shutdown().await?;
    Ok(())
}

/// The person's own dialog, open since before the first cell: only a cell may answer it.
#[tokio::test]
async fn a_cell_answers_a_dialog_in_a_tab_of_somebody_elses_browser() -> Result<()> {
    let person = ActorHandle::spawn();
    person.hold_dialogs(true);
    let page = "data:text/html,<title>-</title><script>setTimeout(()=>{document.title='kept:'+confirm('Discard?')},3000)</script>";
    person.navigate(page.into(), false).await?;
    std::env::set_var(
        "BROWSER_USE_CDP_URL",
        person.debug_target(true).await?.websocket_url,
    );
    let actor = ActorHandle::spawn();
    actor.debug_target(false).await?;
    std::env::remove_var("BROWSER_USE_CDP_URL");
    tokio::time::sleep(Duration::from_secs(4)).await;

    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let began = Instant::now();
    let asked = ok(&repl, "print(page_info())").await;
    assert!(asked.contains("'message': 'Discard?'"), "{asked}");
    let answered = ok(
        &repl,
        "_ = cdp('Page.handleJavaScriptDialog', accept=False); print(js('document.title'))",
    )
    .await;
    assert_eq!(answered, "kept:false\n");
    assert!(began.elapsed() < Duration::from_secs(8));
    actor.shutdown().await?;
    person.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn sessions_reattach_and_only_the_current_tab_reports_network() -> Result<()> {
    let server =
        Server::start(|_| Some(html("<script>setInterval(()=>fetch('/tick'),50)</script>"))).await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let code = format!(
        "url = {:?}\nfirst = new_tab(url)\none = switch_tab(first)\nsecond = new_tab('data:text/html,<title>quiet</title>')\nwait(0.3); drain_events(); wait(0.5)\nprint([e['method'] for e in drain_events() if e['method'].startswith('Network.')])\nprint(switch_tab(first) == one); wait(0.5)\nprint(any(e['session_id'] == one for e in drain_events() if e['method'] == 'Network.requestWillBeSent'))\ncdp('Target.detachFromTarget', sessionId=one)\nprint(js('1 + 1'), switch_tab(first) != one)\nwait(0.2); print(len(drain_events()) <= 500)",
        server.url("/")
    );
    let output = ok(&repl, &code).await;
    let lines: Vec<_> = output
        .lines()
        .filter(|line| !line.starts_with("new_tab"))
        .collect();
    assert_eq!(lines, ["[]", "True", "True", "2 True", "True"]);

    // A command that waits when the tab crashes, and one sent after a crash nobody waited for.
    let crash = "def crash():\n    drain_events()\n    try: cdp('Page.crash', _response_timeout=0.001)\n    except Exception: pass\n    # Linux writes a dump first, which takes seconds\n    while not any(e['method'] == 'Inspector.targetCrashed' for e in drain_events()): wait(0.05)\n    wait(0.2)";
    ok(&repl, crash).await;
    for (code, sent) in [
        ("cdp('Page.crash')", "This command got no answer."),
        ("crash(); js('1')", "Nothing was sent."),
    ] {
        let crashed = run(&repl, code).await.output;
        assert!(
            crashed.contains("RuntimeError: tab-crashed: your tab ") && crashed.contains(sent),
            "{crashed}"
        );
        assert_eq!(ok(&repl, "_ = goto_url('data:text/html,<title>alive</title>'); wait_for_load(); print(js('document.title'))").await, "alive\n");
    }

    // Another tool has brought the crashed tab back already: nothing is left to say about it.
    ok(&repl, "crash()").await;
    actor
        .navigate("data:text/html,<title>back</title>".into(), false)
        .await?;
    assert_eq!(ok(&repl, "print(js('document.title'))").await, "back\n");
    actor.shutdown().await?;
    Ok(())
}
