//! Pages that want to open another app: `mailto:`, `slack:`, `zoommtg:`.
//!
//! Chrome hands `mailto:` to the mail app without asking. For any other it asks, in a prompt no
//! DevTools command sees or closes, and until the tab leaves the site its page gets no mouse and no
//! keys, while every command that sends some succeeds.
//!
//! In a browser launched here a listener in each page stops a link, a script or a form, and the page
//! stays as it is. A frame's first page and a redirect never ask a listener. A block list in the
//! profile stops those, on an error page. It is not written into a profile of the user, nor is
//! anything stopped in an attached browser. There the tab is remembered, and before input goes to it
//! a mouse move is tried out.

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

/// Resolves once an element of ours, 3 pixels wide, lies in the top left corner over all else there,
/// because the page never hears of a mouse over a frame of another site. `lost` tells whether the
/// mouse sent there did not arrive for certain: the page lets us hear of it, and nothing covers the
/// element.
const PLACE_SPOT: &str = r#"(() => {
    const spot = document.createElement('div');
    spot.style.cssText = 'all:initial;position:fixed;left:0;top:0;width:3px;height:3px;background:#000;opacity:.01;z-index:2147483647';
    spot.popover = 'manual';
    (document.querySelector(':modal') ?? document.documentElement).append(spot);
    spot.showPopover?.();
    let heard = false;
    const hear = () => heard = true;
    addEventListener('mousemove', hear, true);
    spot.dispatchEvent(new MouseEvent('mousemove'));
    const audible = heard;
    heard = false;
    globalThis.lost = () => audible && !heard && document.elementFromPoint(1, 1) === spot;
    globalThis.clear = () => {
        spot.remove();
        removeEventListener('mousemove', hear, true);
    };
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

/// Nothing tells of a navigation in a document without an origin (a `data:` page, a sandboxed one), nor
/// of one that a frame starts in the tab around it. The click on a link is heard there too, after
/// every handler of the page, which may have dealt with the link itself: hence a listener at the end
/// of the line for each click, also for one that the page makes while it handles another.
fn listener() -> String {
    format!(
        "{{ const stop = (event, url) => {{ \
            const scheme = /^[a-z][a-z0-9+.-]*(?=:)/i.exec(url)?.[0].toLowerCase(); \
            if (!scheme || {}.includes(scheme)) return; \
            event.preventDefault(); \
            {BINDING}(url); \
        }}; \
        navigation.addEventListener('navigate', event => stop(event, event.destination.url), {{ capture: true }}); \
        const clicked = event => {{ \
            const link = event.composedPath().find(node => node.matches?.('a[*|href], area[href]')); \
            if (link && event.button !== 2 && !link.isContentEditable && !event.defaultPrevented) \
                stop(event, (link.href.baseVal ?? link.href).trim()); \
        }}; \
        for (const type of ['click', 'auxclick']) \
            addEventListener(type, event => {{ \
                const last = heard => {{ \
                    if (heard !== event) return; \
                    removeEventListener(type, last); \
                    clicked(event); \
                }}; \
                addEventListener(type, last); \
            }}, {{ capture: true }}); }}",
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

/// The links pages wanted to open.
#[derive(Debug, Default)]
pub(crate) struct AppLinks {
    /// Those Chrome may be asking about now.
    asked: Mutex<HashMap<Under, Asked>>,
}

/// The tab that a prompt is over.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Under {
    Tab(String),
    /// One that this tab opened. It asks before we are attached to it, and only its opener is known.
    NewTabOf(String),
}

#[derive(Debug, Clone)]
struct Asked {
    link: String,
    at: Instant,
    told: bool,
}

impl AppLinks {
    fn asked(&self) -> MutexGuard<'_, HashMap<Under, Asked>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The line about a tab that is not ours, once, for a client that drives it.
    pub(crate) fn untold(&self, target_id: &str) -> Option<String> {
        let mut all = self.asked();
        let of_tab = [Under::Tab, Under::NewTabOf].map(|under| under(target_id.to_owned()));
        let mut of_tab = all.iter_mut().filter(|(under, _)| of_tab.contains(under));
        let (_, asked) = of_tab.find(|(_, asked)| !asked.told)?;
        asked.told = true;
        Some(asked_line(&asked.link))
    }
}

/// Runs until the connection ends.
pub(crate) async fn watch(events: PageEvents, browser: Weak<SharedBrowser>, attached: bool) {
    let messages = async {
        let browser = browser.upgrade()?;
        let browser = browser.read().await;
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
                on_asked(&events, target_id, Under::Tab, &params["request"]["url"]);
                continue;
            }
            // A page of ours is held until we are attached to it, and then tells of it itself.
            Some("Page.windowOpen") if attached => {
                on_asked(&events, target_id, Under::NewTabOf, &params["url"]);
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
fn on_asked(events: &PageEvents, target_id: &str, under: fn(String) -> Under, link: &Value) {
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
    all.insert(under(target_id.to_owned()), asked);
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

    /// Fails when Chrome's prompt keeps mouse and keys from the page, for certain. Costs nothing in a
    /// tab that never asked for another app.
    pub(crate) async fn require_input(&self) -> Result<()> {
        let links = self.events.app_links();
        let over = |under: Under| {
            let asked = links.asked().get(&under).cloned()?;
            Some((under, asked))
        };
        let opener = self.page.opener_id().as_ref();
        let found = over(Under::Tab(self.target_id()))
            .or_else(|| over(Under::NewTabOf(opener?.inner().clone())));
        let Some((under, asked)) = found else {
            return Ok(());
        };
        if self.loses_input().await.unwrap_or(false) {
            bail!(
                "nothing was sent: Chrome shows a prompt for {}, which opens in another app, and until \
                 it is answered this tab takes no clicks and no keys. The user can answer it in the \
                 browser; opening another site in this tab clears it too",
                shown(&asked.link)
            );
        }
        if asked.at.elapsed() > PROMPT_DELAY {
            links.asked().remove(&under);
        }
        Ok(())
    }

    /// Moves the mouse to a spot of ours and asks the page whether it got there.
    async fn loses_input(&self) -> Result<bool> {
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
        eval(PLACE_SPOT).await?;
        let mouse = DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MouseMoved)
            .x(1.0)
            .y(1.0)
            .build()
            .map_err(|error| anyhow!("failed to build mouse event: {error}"))?;
        let mut lost = true;
        for _ in 0..20 {
            self.page.execute(mouse.clone()).await?;
            lost = eval("lost()").await?.result.result.value == Some(Value::Bool(true));
            if !lost {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        eval("clear()").await?;
        Ok(lost)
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
