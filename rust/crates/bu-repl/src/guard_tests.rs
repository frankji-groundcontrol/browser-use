//! A page the URL policy forbids never gets a request, whoever asks for it.
//!
//! The policy allows `localhost`; `Sites::secret` is the server that must hear nothing, at 127.0.0.1.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::Result;
use bu_actor::{ActorHandle, BrowserUrlPolicy};

use crate::{
    test_server::{answer, html, redirect, Server},
    Mode, Repl,
};

struct Sites {
    open: Server,
    secret: Server,
}

/// The ways out of the start page, by the index of the element to click: where each one leads.
const WAYS: [&str; 7] = [
    "/link", "/hopped", "/blank", "/hopped", "/opened", "/script", "/form",
];

impl Sites {
    async fn start() -> Self {
        let secret = Server::start(|_| Some(html("<title>secret</title>"))).await;
        let bad = secret.url("");
        let expired = AtomicBool::new(false);
        let open = Server::start(move |path| {
            Some(match path {
                "/once" if expired.swap(true, Ordering::Relaxed) => {
                    redirect(&format!("{bad}/expired"))
                }
                "/once" => answer("200 OK", "Content-Type: text/html\r\nCache-Control: no-store", "ok"),
                "/later" => html(format!(
                    "<title>later</title><script>setTimeout(() => {{ location.href = '{bad}/later' }}, 1500)</script>"
                )),
                "/hop" => redirect(&format!("{bad}/hopped")),
                "/start" => html(format!(
                    "<title>start</title><a href='{bad}/link'>a</a> <a href=/hop>b</a> \
                     <a target=_blank href='{bad}/blank'>c</a> <a target=_blank href=/hop>d</a> \
                     <button onclick=\"window.open('{bad}/opened')\">e</button> \
                     <button onclick=\"location.href='{bad}/script'\">f</button> \
                     <form method=post action='{bad}/form'><button name=n value='\u{1f600}'>g</button></form>"
                )),
                "/meta" => html(format!(
                    "<title>meta</title><meta http-equiv=refresh content='0;url={bad}/meta'>"
                )),
                "/frame" => html(format!(
                    "<title>frame</title><iframe src='{bad}/inner'></iframe><img src='{bad}/image'>"
                )),
                _ => html("<title>other</title>"),
            })
        })
        .await;
        Self { open, secret }
    }

    fn page(&self, path: &str) -> String {
        self.open.other_site(path)
    }

    fn refusal(&self, path: &str) -> String {
        format!(
            "blocked: 127.0.0.1 is not in allowed_domains (localhost). The browser did not load {}",
            self.secret.url(path)
        )
    }

    /// What the secret server was asked for. Chrome asks for icons on its own.
    fn leaked(&self) -> Vec<String> {
        let paths = self.secret.requests().into_iter();
        let paths = paths.map(|request| request.split(' ').nth(1).unwrap_or_default().to_owned());
        paths.filter(|path| path != "/favicon.ico").collect()
    }
}

fn localhost_only() -> BrowserUrlPolicy {
    BrowserUrlPolicy {
        allowed_domains: vec!["localhost".into()],
        ..Default::default()
    }
}

/// The notices of the browser tools, waited for: a page can take its time.
async fn told(actor: &ActorHandle) -> Result<Vec<String>> {
    for _ in 0..30 {
        let notices = actor.take_notices().await?;
        if !notices.is_empty() {
            return Ok(notices);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(Vec::new())
}

/// A server that drives somebody else's browser.
async fn attach_to(person: &ActorHandle) -> Result<ActorHandle> {
    let address = person.debug_target(true).await?.websocket_url;
    std::env::set_var("BROWSER_USE_CDP_URL", address);
    let actor = ActorHandle::spawn();
    let attached = actor.debug_target(false).await;
    std::env::remove_var("BROWSER_USE_CDP_URL");
    attached?;
    actor.set_policy(localhost_only()).await?;
    Ok(actor)
}

async fn cell(repl: &Repl, code: &str) -> String {
    repl.exec(code, Duration::from_secs(60)).await.output
}

#[tokio::test]
async fn no_way_out_of_a_page_reaches_a_forbidden_site() -> Result<()> {
    let sites = Sites::start().await;
    let actor = ActorHandle::spawn();
    actor.set_policy(localhost_only()).await?;
    let start = sites.page("/start");
    actor.navigate(start.clone(), false).await?;
    actor.get_state(false).await?;
    for (index, path) in WAYS.into_iter().enumerate() {
        actor.click(index, false).await?;
        assert_eq!(
            told(&actor).await?,
            [format!("[{}]", sites.refusal(path))],
            "element {index}, told once"
        );
        let page = actor.page_state().await?;
        assert_eq!((page.url, page.title), (start.clone(), "start".into()));
    }
    actor.navigate(sites.page("/meta"), false).await?;
    assert_eq!(
        told(&actor).await?,
        [format!("[{}]", sites.refusal("/meta"))]
    );
    assert_eq!(actor.page_state().await?.title, "meta");
    for tab in actor.list_tabs().await? {
        assert!(!tab.url.contains("127.0.0.1"), "{tab:?}");
    }
    assert_eq!(sites.leaked(), Vec::<String>::new());
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_navigation_of_ours_that_ends_on_a_forbidden_site_says_so_itself() -> Result<()> {
    let sites = Sites::start().await;
    let actor = ActorHandle::spawn();
    actor.set_policy(localhost_only()).await?;
    let (start, hop) = (sites.page("/start"), sites.page("/hop"));
    actor.navigate(sites.page("/one"), false).await?;
    actor.navigate(start.clone(), true).await?;
    let refusal = sites.refusal("/hopped");
    for new_tab in [false, true] {
        let error = actor.navigate(hop.clone(), new_tab).await.unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            format!("navigation blocked by security policy: {refusal}")
        );
        assert_eq!(actor.take_notices().await?, Vec::<String>::new());
        assert_eq!(
            actor.page_state().await?.url,
            start,
            "still the current tab"
        );
        assert_eq!(actor.list_tabs().await?.len(), 2);
    }

    let repl = Repl::new(actor.clone(), Mode::Agent);
    for code in [
        format!("goto_url({hop:?})"),
        format!("goto_url({start:?}); wait_for_load(); goto_url({hop:?})"),
        format!("new_tab({hop:?})"),
    ] {
        let output = cell(&repl, &code).await;
        let error = format!("PermissionError: {refusal}");
        assert!(output.trim_end().ends_with(&error), "{code}: {output}");
        assert_eq!(output.matches("did not load").count(), 1, "{output}");
    }
    // Nobody waits for these, so the reply says it, before anything the cell printed.
    let (link, blank) = (sites.secret.url("/js"), format!("[{refusal}]\nTrue\n"));
    let output = cell(
        &repl,
        &format!("goto_url({start:?}); wait_for_load(); js(\"location.href = '{link}'\"); wait(0.5); page_info()['title']"),
    )
    .await;
    assert_eq!(output, format!("[{}]\nstart\n", sites.refusal("/js")));
    let output = cell(
        &repl,
        &format!("tab = cdp('Target.createTarget', url={hop:?})['targetId']; wait(0.5); switch_tab(tab); js('document.title') == ''"),
    )
    .await;
    assert_eq!(output, blank);
    assert_eq!(actor.take_notices().await?, Vec::<String>::new());
    assert_eq!(sites.leaked(), Vec::<String>::new());
    actor.shutdown().await?;
    Ok(())
}

/// As `retry_with_browser_use_agent` does with its `allowed_domains`.
#[tokio::test]
async fn the_guard_follows_the_policy_in_force_both_ways() -> Result<()> {
    let sites = Sites::start().await;
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let start = sites.page("/start");
    let leave = |path: &str| {
        let to = sites.secret.url(path);
        format!("goto_url({start:?}); wait_for_load(); js(\"location.href = '{to}'\"); wait(0.5); wait_for_load(); print(js('document.title'))")
    };
    assert_eq!(cell(&repl, &leave("/1")).await, "secret\n");
    for round in 0..3 {
        let base = actor.set_policy(localhost_only()).await?;
        assert_eq!(cell(&repl, &leave("/no")).await, "start\n", "{round}");
        // Back in the history there is a page that is forbidden by now.
        let code = format!(
            "goto_url({:?}); wait_for_load(); goto_url({start:?}); wait_for_load()",
            sites.secret.url("/before")
        );
        actor.set_policy(base.clone()).await?;
        cell(&repl, &code).await;
        actor.set_policy(localhost_only()).await?;
        let back = actor.go_back().await.unwrap_err().to_string();
        let refused = "navigation blocked by security policy: blocked: 127.0.0.1 is not in";
        assert!(back.starts_with(refused), "{back}");
        assert_eq!(actor.page_state().await?.url, start);
        actor.set_policy(base).await?;
        assert_eq!(cell(&repl, &leave("/2")).await, "secret\n", "{round}");
    }
    let expected = ["/1", "/before", "/2", "/before", "/2", "/before", "/2"];
    assert_eq!(sites.leaked(), expected);
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn frames_and_images_of_a_forbidden_site_still_load() -> Result<()> {
    let sites = Sites::start().await;
    let actor = ActorHandle::spawn();
    actor.set_policy(localhost_only()).await?;
    actor.navigate(sites.page("/frame"), false).await?;
    let again = format!(
        "document.querySelector('iframe').src = '{}'; true",
        sites.secret.url("/again")
    );
    actor.evaluate(&again).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut seen = sites.leaked();
    seen.sort();
    assert_eq!(seen, ["/again", "/image", "/inner"]);
    assert_eq!(actor.take_notices().await?, Vec::<String>::new());
    assert_eq!(actor.page_state().await?.title, "frame");
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_cells_own_interception_works_and_cannot_switch_the_guard_off() -> Result<()> {
    let sites = Sites::start().await;
    let actor = ActorHandle::spawn();
    actor.set_policy(localhost_only()).await?;
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let code = format!(
        "
import json
def go(url, pump=True):
    seen = []
    js('setTimeout(() => {{ location.href = ' + json.dumps(url) + ' }}, 0)')
    for _ in range(12):
        for e in drain_events() if pump else []:
            if e['method'] == 'Fetch.requestPaused':
                seen.append(e['params']['request']['url'].split('/')[-1])
                try: cdp('Fetch.continueRequest', requestId=e['params']['requestId'])
                except RuntimeError as error: pass
        wait(0.05)
    print(seen, js('document.title'))
goto_url({:?}); wait_for_load()
cdp('Fetch.enable', patterns=[{{'urlPattern': '*', 'resourceType': 'Document'}}])
go({:?}); go({:?})
cdp('Fetch.disable')
go({:?}, pump=False); go({:?}, pump=False)
",
        sites.page("/start"),
        sites.page("/one"),
        sites.secret.url("/paused"),
        sites.secret.url("/after"),
        sites.page("/start"),
    );
    let output = cell(&repl, &code).await;
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines[0], "['one'] other", "{output}");
    assert!(lines[1].ends_with(" other"), "{output}");
    assert_eq!(lines[2..], ["[] other", "[] start"], "{output}");
    assert_eq!(sites.leaked(), Vec::<String>::new());
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn in_somebody_elses_browser_only_our_tabs_are_guarded() -> Result<()> {
    let sites = Sites::start().await;
    let person = ActorHandle::spawn();
    let theirs = Repl::new(person.clone(), Mode::Mcp);
    let start = sites.page("/start");
    person.navigate(start.clone(), false).await?;
    let actor = attach_to(&person).await?;

    // A tab of ours, opened by a browser tool, and one opened by a cell.
    actor.navigate(start.clone(), true).await?;
    actor.get_state(false).await?;
    actor.click(0, false).await?;
    let refused = format!("[{}]", sites.refusal("/link"));
    assert_eq!(told(&actor).await?, [refused]);
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let hop = sites.page("/hop");
    for code in [
        format!("goto_url({hop:?})"),
        format!("cdp('Target.createTarget', url={hop:?})"),
    ] {
        let output = cell(&repl, &code).await;
        assert!(output.contains(&sites.refusal("/hopped")), "{output}");
        assert_eq!(person.list_tabs().await?.len(), 2, "no tab is left behind");
    }
    let leave = |path: &str| format!("js(\"location.href = '{}'\")", sites.secret.url(path));
    let popup = format!(
        "tab = new_tab({start:?}); wait_for_load(); {}; wait(0.5); print(js('document.title'))
js(\"void window.open('/popup')\"); wait(1)
switch_tab([t for t in list_tabs() if t['url'].endswith('/popup')][0]); {}; wait(0.5); print(js('document.title'))",
        leave("/cell"),
        leave("/popup"),
    );
    let output = repl.exec(&popup, Duration::from_secs(60)).await;
    let lines: Vec<_> = output.output.lines().skip(1).collect();
    assert_eq!(lines, ["start", "other"], "{output:?}");
    for path in ["/cell", "/popup"] {
        let refused = format!("[{}]", sites.refusal(path));
        assert!(output.notices.contains(&refused), "{output:?}");
    }
    assert_eq!(sites.leaked(), Vec::<String>::new());

    // The person goes where they like meanwhile, and nobody hears of it.
    let own = format!("{}; wait(0.5); print(js('document.title'))", leave("/own"));
    assert_eq!(cell(&theirs, &own).await, "secret\n");
    assert_eq!(sites.leaked(), ["/own"]);
    assert_eq!(actor.take_notices().await?, Vec::<String>::new());

    actor.shutdown().await?;
    person.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn in_somebody_elses_browser_new_tab_leaves_their_blank_tab_alone() -> Result<()> {
    let sites = Sites::start().await;
    let person = ActorHandle::spawn();
    let actor = attach_to(&person).await?;
    let hop = sites.page("/hop");
    // Asked to use their tab we do, but we may not hold its pages.
    let error = actor.navigate(hop.clone(), false).await.unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("The tab shows it: browser-use did not open"),
        "{error}"
    );
    assert_eq!(person.page_state().await?.title, "secret");
    person.navigate("about:blank".into(), false).await?;

    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let output = cell(&repl, &format!("new_tab({hop:?})")).await;
    assert!(output.contains(&sites.refusal("/hopped")), "{output}");
    let start = sites.page("/start");
    let code = format!("new_tab({start:?}); wait_for_load(); print(len(list_tabs()))");
    let output = cell(&repl, &code).await;
    assert!(
        output.ends_with("\n2\n"),
        "our own blank tab is used again: {output}"
    );
    assert_eq!(person.page_state().await?.url, "about:blank");
    assert_eq!(sites.leaked(), ["/hopped"], "only from their tab");

    // A tab that a browser tool opened is ours in a cell as well.
    let base = actor.set_policy(BrowserUrlPolicy::default()).await?;
    actor.navigate(sites.secret.url("/before"), true).await?;
    actor.set_policy(base).await?;
    let output = cell(&repl, "js('1')").await;
    assert!(
        output.contains("navigated that tab to about:blank"),
        "{output}"
    );
    actor.shutdown().await?;
    person.shutdown().await?;
    Ok(())
}

/// Sign-in windows and download links open and close at once.
#[tokio::test]
async fn in_somebody_elses_browser_a_popup_that_closed_does_not_delay_the_guard() -> Result<()> {
    let sites = Sites::start().await;
    let person = ActorHandle::spawn();
    let actor = attach_to(&person).await?;
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let code = format!(
        "new_tab({:?}); wait_for_load()
for _ in range(3): js(\"window.open('/brief').close()\")
js(\"void window.open('/later')\"); wait(3)
print([t['title'] for t in list_tabs() if t['url'].endswith('/later')])",
        sites.page("/start")
    );
    let outcome = repl.exec(&code, Duration::from_secs(60)).await;
    assert!(outcome.output.ends_with("\n['later']\n"), "{outcome:?}");
    let refused = format!("[{}]", sites.refusal("/later"));
    assert!(outcome.notices.contains(&refused), "{outcome:?}");
    assert_eq!(sites.leaked(), Vec::<String>::new());
    actor.shutdown().await?;
    person.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn going_back_to_a_page_that_leads_to_a_forbidden_site_by_now_is_an_error() -> Result<()> {
    let sites = Sites::start().await;
    let actor = ActorHandle::spawn();
    actor.set_policy(localhost_only()).await?;
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let start = sites.page("/start");
    // A page with a popup is not kept in the back/forward cache.
    let code = format!(
        "goto_url({:?}); wait_for_load(); js('void window.open()'); goto_url({start:?}); wait_for_load()",
        sites.page("/once")
    );
    cell(&repl, &code).await;
    let error = actor.go_back().await.unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        format!(
            "navigation blocked by security policy: {}",
            sites.refusal("/expired")
        )
    );
    assert_eq!(actor.take_notices().await?, Vec::<String>::new());
    assert_eq!(actor.page_state().await?.url, start);
    assert_eq!(sites.leaked(), Vec::<String>::new());
    actor.shutdown().await?;
    Ok(())
}
