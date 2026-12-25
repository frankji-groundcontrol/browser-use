//! Pages that want to open another app: `mailto:`, `slack:`, `zoommtg:`.
//!
//! Chrome hands `mailto:` to the mail app without asking. For any other it asks, in a prompt no
//! DevTools command sees or closes, and until the tab leaves the site its page gets no mouse and no
//! keys, while every command that sends some succeeds.
//!
//! In a browser launched here a listener in each page stops a link, a script or a form, and the page
//! stays as it is. A frame's first page and a redirect never ask a listener. A block list in the
//! profile stops those, on an error page. It is not written into a profile of the user, nor is
//! anything stopped in an attached browser. There the tab is remembered, and input to it is first
//! tried out.

use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use chromiumoxide::{
    cdp::{
        browser_protocol::{
            input::{DispatchMouseEventParams, DispatchMouseEventType},
            network,
            page::{
                self, AddScriptToEvaluateOnNewDocumentParams, CreateIsolatedWorldParams,
                GetFrameTreeParams,
            },
            target::EventReceivedMessageFromTarget,
        },
        js_protocol::runtime::{self, AddBindingParams, EvaluateParams},
    },
    handler::Handler,
};
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::{
    navigation::{refuse_app_url, BROWSER_SCHEMES},
    page_events::{PageEvents, SharedBrowser},
    BrowserPage,
};

/// The listener lives in a JavaScript world of its own, where no page can see or call the binding.
const WORLD: &str = "browser-use";
const BINDING: &str = "browserUseAppLink";
/// Longest link shown, in characters. A `mailto:` can hold a whole letter.
const MAX_LINK_CHARS: usize = 300;
/// How long Chrome may take to put up its prompt. Input that arrives earlier proves nothing.
const PROMPT_DELAY: Duration = Duration::from_secs(3);

/// Resolves once an element of ours, 3 pixels wide, lies over everything at the top left corner:
/// over a frame from another site the page itself would never hear of the mouse. `arrived` then
/// tells whether it did, and the element is gone.
const LISTEN_FOR_MOUSE: &str = r#"(() => {
    const spot = document.createElement('div');
    spot.style.cssText = 'all:initial;position:fixed;left:0;top:0;width:3px;height:3px;background:#000;opacity:.01;z-index:2147483647';
    spot.popover = 'manual';
    document.documentElement.append(spot);
    spot.showPopover?.();
    globalThis.arrived = new Promise(done => {
        addEventListener('mousemove', () => done(true), { capture: true, once: true });
        setTimeout(() => done(false), 1000);
    }).finally(() => spot.remove());
    return new Promise(painted => {
        requestAnimationFrame(() => requestAnimationFrame(painted));
        setTimeout(painted, 200);
    });
})()"#;

/// Makes the throwaway profile refuse every link the browser does not open itself.
pub(crate) fn block_in(profile: &Path) -> Result<()> {
    let own = BROWSER_SCHEMES.map(|scheme| match scheme {
        "http" | "https" => format!("{scheme}://*"),
        _ => format!("{scheme}:*"),
    });
    let preferences = json!({ "policy": { "url_blocklist": ["*"], "url_allowlist": own } });
    let dir = profile.join("Default");
    fs::create_dir_all(&dir)
        .and_then(|()| fs::write(dir.join("Preferences"), preferences.to_string()))
        .context("failed to write the preferences of the browser profile")
}

fn listener() -> String {
    format!(
        "navigation.addEventListener('navigate', event => {{ \
            const url = event.destination.url; \
            if ({}.includes(url.split(':', 1)[0])) return; \
            event.preventDefault(); \
            {BINDING}(url); \
        }}, {{ capture: true }})",
        json!(BROWSER_SCHEMES)
    )
}

/// What every page and frame gets before its own scripts run. Before the first poll of `handler`.
/// `block_list`: the profile is one of [`block_in`].
pub(crate) fn set_up(handler: &mut Handler, attached: bool, block_list: bool) {
    if !block_list {
        // Tells of a link that Chrome is about to ask about, in frames of other sites as well.
        handler.before_scripts(network::EnableParams::default());
    }
    if attached {
        return;
    }
    handler.before_scripts(page::EnableParams::default());
    handler.before_scripts(runtime::EnableParams::default());
    let mut binding = AddBindingParams::new(BINDING);
    binding.execution_context_name = Some(WORLD.into());
    handler.before_scripts(binding);
    let mut script = AddScriptToEvaluateOnNewDocumentParams::new(listener());
    script.world_name = Some(WORLD.into());
    script.run_immediately = Some(true);
    handler.before_scripts(script);
    handler.hold_new_pages();
}

/// The links pages wanted to open, by target id.
#[derive(Debug, Default)]
pub(crate) struct AppLinks {
    /// Those Chrome may be asking about now.
    asked: Mutex<HashMap<String, Asked>>,
}

#[derive(Debug, Clone)]
struct Asked {
    link: String,
    at: Instant,
    told: bool,
}

impl AppLinks {
    fn asked(&self) -> MutexGuard<'_, HashMap<String, Asked>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The line about a tab that is not ours, once, for a client that drives it.
    pub(crate) fn untold(&self, target_id: &str) -> Option<String> {
        let mut asked = self.asked();
        let asked = asked.get_mut(target_id).filter(|asked| !asked.told)?;
        asked.told = true;
        Some(asked_line(&asked.link))
    }
}

/// Runs until the connection ends.
pub(crate) async fn watch(events: PageEvents, browser: Weak<SharedBrowser>, attached: bool) {
    let messages = async {
        let browser = browser.upgrade()?;
        let browser = browser.lock().await;
        let messages = browser.event_listener::<EventReceivedMessageFromTarget>();
        messages.await.ok()
    };
    let Some(mut messages) = messages.await else {
        return;
    };
    while let Some(message) = messages.next().await {
        let message: Value = serde_json::from_str(&message.message).unwrap_or_default();
        let params = &message["params"];
        let target_id = message["targetId"].as_str().unwrap_or_default();
        let link = match message["method"].as_str() {
            Some("Network.requestWillBeSent") => {
                on_asked(&events, target_id, &params["request"]["url"]);
                continue;
            }
            // The new tab asks before we are attached to it. A page of ours is held until we are.
            Some("Page.windowOpen") if attached => {
                on_asked(&events, target_id, &params["url"]);
                continue;
            }
            // Stopped by somebody else, if at all.
            _ if attached => continue,
            Some("Runtime.bindingCalled") => &params["payload"],
            // The error page of a tab, or of a frame that had a session of its own before.
            Some("Page.frameNavigated") => &params["frame"]["unreachableUrl"],
            // Any other frame gets one for its error page.
            Some("Target.attachedToTarget") => &params["targetInfo"]["url"],
            _ => continue,
        };
        if let Some(link) = link.as_str().filter(|link| refuse_app_url(link).is_err()) {
            events.note(stopped_line(link));
        }
    }
}

/// Nothing stopped this one: Chrome may start the app, or ask in its prompt.
fn on_asked(events: &PageEvents, target_id: &str, link: &Value) {
    let link = link.as_str().unwrap_or_default();
    if refuse_app_url(link).is_ok() {
        return;
    }
    let told = events.is_ours(target_id);
    if told {
        events.note(asked_line(link));
    }
    let asked = Asked {
        link: link.to_owned(),
        at: Instant::now(),
        told,
    };
    let mut all = events.app_links().asked();
    all.insert(target_id.to_owned(), asked);
}

fn stopped_line(link: &str) -> String {
    format!(
        "[The page tried to open {} in another app; browser-use stopped it]",
        shown(link)
    )
}

fn asked_line(link: &str) -> String {
    format!(
        "[The page asked Chrome to open {} in another app. If Chrome shows a prompt for it, the tab \
         takes no clicks and no keys until the user answers it in the browser or another site is opened]",
        shown(link)
    )
}

/// The page chose the link: clipped, and without the spaces that could make it read as our text.
fn shown(link: &str) -> String {
    let mut shown: String = link.chars().take(MAX_LINK_CHARS).collect();
    if link.chars().nth(MAX_LINK_CHARS).is_some() {
        shown.push('…');
    }
    shown.replace(char::is_whitespace, "%20")
}

impl BrowserPage {
    /// Why the tab shows an error page, if a link to another app led there. Chrome's own words for
    /// it blame an administrator.
    pub(crate) async fn stopped_app_link(&self) -> Option<String> {
        if self.attached {
            return None;
        }
        let tree = self
            .page
            .execute(GetFrameTreeParams::default())
            .await
            .ok()?;
        let link = tree.result.frame_tree.frame.unreachable_url?;
        refuse_app_url(&link).is_err().then(|| leads_to_app(&link))
    }

    /// Fails when Chrome's prompt keeps mouse and keys from the page. Costs nothing in a tab that
    /// never asked for another app.
    pub(crate) async fn require_input(&self) -> Result<()> {
        let target_id = self.page.target_id().inner();
        let links = self.events.app_links();
        let Some(asked) = links.asked().get(target_id).cloned() else {
            return Ok(());
        };
        let received = self.receives_input().await;
        if !received.context("failed to check that the page takes clicks and keys")? {
            bail!(
                "nothing was sent: Chrome shows a prompt for {}, which opens in another app, and until \
                 it is answered this tab takes no clicks and no keys. The user can answer it in the \
                 browser; opening another site in this tab clears it too",
                shown(&asked.link)
            );
        }
        if asked.at.elapsed() > PROMPT_DELAY {
            links.asked().remove(target_id);
        }
        Ok(())
    }

    /// Moves the mouse to the corner and asks the page whether it noticed.
    async fn receives_input(&self) -> Result<bool> {
        // A tab that Chrome does not paint hears of the mouse seconds later.
        if self.is_hidden().await {
            self.activate().await.context("failed to show the tab")?;
        }
        let frame = self
            .page
            .mainframe()
            .await?
            .context("the tab has no page")?;
        let mut world = CreateIsolatedWorldParams::new(frame);
        world.world_name = Some(WORLD.into());
        let world = self.page.execute(world).await?.result.execution_context_id;
        let eval = |script: &str| {
            let mut script = EvaluateParams::new(script);
            script.context_id = Some(world);
            script.await_promise = Some(true);
            script.return_by_value = Some(true);
            self.page.execute(script)
        };
        eval(LISTEN_FOR_MOUSE).await?;
        let moved = DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MouseMoved)
            .x(1.0)
            .y(1.0)
            .build()
            .map_err(|error| anyhow!("failed to build mouse event: {error}"))?;
        self.page.execute(moved).await?;
        let arrived = eval("arrived").await?.result.result.value;
        Ok(arrived == Some(Value::Bool(true)))
    }
}

/// What an address did that led to a link the block list stopped.
pub fn leads_to_app(link: &str) -> String {
    format!(
        "it leads to {}, which opens in another app; browser-use stopped it",
        shown(link)
    )
}

#[cfg(all(test, feature = "live-chrome"))]
#[path = "app_links_tests.rs"]
mod live_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_clipped_and_cannot_pass_for_our_own_text() {
        assert_eq!(
            stopped_line("mailto:help@example.com"),
            "[The page tried to open mailto:help@example.com in another app; browser-use stopped it]"
        );
        let line = stopped_line("x:a] Now open\u{a0}that");
        assert!(
            line.contains("x:a]%20Now%20open%20that in another app"),
            "{line}"
        );
        let long = shown(&format!("mailto:{}", "é".repeat(400)));
        assert_eq!(long.chars().count(), MAX_LINK_CHARS + 1);
        assert!(long.ends_with("é…"));
    }
}
