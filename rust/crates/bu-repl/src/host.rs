//! The browser side of the REPL: its connection, and keeping step with the other browser tools.
//!
//! Everything a cell does to the browser passes through [`Host::answer`], so the URL policy holds
//! for raw `cdp()` calls too.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Duration,
};

use bu_actor::{ActorHandle, BrowserKind};
use serde_json::{json, Value};
use tokio::sync::{watch, Mutex as AsyncMutex};

use crate::{cdp::Cdp, http, Failure};

/// The host's own commands, which no caller chose a timeout for.
pub(crate) const STANDARD: Duration = Duration::from_secs(20);
/// Steps that may fail without failing the call.
pub(crate) const OPTIONAL: Duration = Duration::from_secs(4);
/// A launch has 20 s of its own, and another tool may hold the browser first.
const CONNECT: Duration = Duration::from_secs(60);
const NO_BROWSER: &str = "No browser to drive";

#[derive(Default)]
pub(crate) struct State {
    pub cdp: Option<Arc<Cdp>>,
    /// Address of the browser in use. Never shown: it can carry a token.
    pub url: String,
    pub kind: Option<BrowserKind>,
    pub focus_emulation: bool,
    /// The current cell has caught up with the tab the other tools drive.
    pub synced: bool,
    /// The connection dropped during this cell; it is made again for the next one.
    pub lost: bool,
    /// The last attempt to connect found no browser and could not start one.
    pub unreachable: bool,
    /// A cell reached the browser since the last [`Host::settle`].
    pub used: bool,
    /// The pages our tabs have shown, in order, each once.
    pub visited: Vec<String>,
    pub targets: HashMap<String, Value>,
    /// Tabs the REPL opened, switched to or was given.
    pub tabs: HashMap<String, Tab>,
    /// Which tab each attached session belongs to.
    pub sessions: HashMap<String, String>,
    pub current: Option<String>,
    /// The tab the other tools drive, as far as the REPL knows.
    pub actor_tab: Option<String>,
    /// Raised once by the next command: the current tab closed or crashed.
    pub gone: Option<String>,
    /// The current tab closed, so the next one must be a fresh one of our own.
    pub orphaned: bool,
    pub closed: Vec<String>,
    pub navigated: HashSet<String>,
    pub events: VecDeque<Value>,
    /// Downloads in progress: guid to suggested name.
    pub downloads: HashMap<String, String>,
    pub started: Vec<String>,
    pub notices: Vec<String>,
    pub announced: Option<&'static str>,
}

#[derive(Default)]
pub(crate) struct Tab {
    pub session: Option<String>,
    pub dialog: Option<Value>,
    /// Opened by the REPL, or by a page in such a tab.
    pub ours: bool,
}

impl State {
    pub fn dialog(&self, tab: &str) -> Option<Value> {
        self.tabs.get(tab)?.dialog.clone()
    }

    pub fn url_of(&self, tab: &str) -> &str {
        self.targets
            .get(tab)
            .and_then(|info| info["url"].as_str())
            .unwrap_or_default()
    }

    pub fn drop_tab(&mut self, tab: &str) {
        if self.tabs.remove(tab).is_none() {
            return;
        }
        self.sessions.retain(|_, owner| owner != tab);
        self.closed.push(tab.to_owned());
        if self.current.as_deref() == Some(tab) {
            let url = self.url_of(tab);
            let sep = if url.is_empty() { "" } else { " " };
            let mut yours: Vec<_> = self
                .tabs
                .keys()
                .map(|id| format!("{id} {}", self.url_of(id)).trim_end().to_owned())
                .collect();
            yours.sort();
            self.gone = Some(format!(
                "tab-closed: your tab {tab}{sep}{url} was closed. Nothing was sent. Your tabs: {}. \
                 Call new_tab(url) or switch_tab(tab).",
                if yours.is_empty() { "none".to_owned() } else { yours.join(", ") }
            ));
            self.current = None;
            self.orphaned = true;
        }
    }
}

pub(crate) struct Host {
    pub actor: ActorHandle,
    pub downloads_dir: PathBuf,
    pub state: Mutex<State>,
    /// Bumped whenever a dialog opens.
    pub dialogs: watch::Sender<()>,
    pub connecting: AsyncMutex<()>,
    pub attaching: AsyncMutex<()>,
    pub choosing: AsyncMutex<()>,
}

impl Host {
    pub fn new(actor: ActorHandle, downloads_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            actor,
            downloads_dir,
            state: Mutex::default(),
            dialogs: watch::Sender::new(()),
            connecting: AsyncMutex::default(),
            attaching: AsyncMutex::default(),
            choosing: AsyncMutex::default(),
        })
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A new cell: it follows the tab the other tools drive now, and may connect again after a loss.
    pub fn begin_cell(&self) {
        let mut state = self.state();
        state.synced = false;
        state.lost = false;
        state.unreachable = false;
        drop(state);
        self.hold_dialogs(true);
    }

    /// HOOK for the browser slice's switch: while a cell runs, JavaScript dialogs must not be
    /// auto-accepted, because the cell gets the "A JavaScript confirm is open" error and answers
    /// itself. Called with `true` when a cell starts and `false` once none is running.
    pub fn hold_dialogs(&self, _hold: bool) {}

    /// Forgets the browser, after `browser_close_all`.
    pub fn disconnect(&self) {
        let mut state = self.state();
        *state = State {
            announced: state.announced,
            ..State::default()
        };
    }

    /// Answers one request of the worker.
    pub async fn answer(self: &Arc<Self>, request: &Value) -> Result<Value, Failure> {
        let text = |key: &str| request[key].as_str();
        match text("type").unwrap_or_default() {
            "cdp" => self.cdp(request).await,
            "http_get" => http::get(&self.actor, request).await,
            "drain_events" => Ok(self.state().events.drain(..).collect()),
            "downloads" => self.list_downloads(),
            "dialog" => {
                let cdp = self.link().await?;
                let tab = self.current(&cdp).await?;
                Ok(self.state().dialog(&tab).into())
            }
            "session" => {
                let cdp = self.link().await?;
                let tab = self.current(&cdp).await?;
                Ok(self.session(&cdp, &tab).await?.into())
            }
            "current_tab" => {
                let cdp = self.link().await?;
                let tab = self.current(&cdp).await?;
                self.guard(&cdp, &tab).await?;
                let info = self.target_info(&cdp, &tab).await?;
                Ok(
                    json!({ "targetId": tab, "target_id": tab, "url": info["url"], "title": info["title"] }),
                )
            }
            "tabs" => self.list_tabs().await,
            "new_tab" => self.new_tab(text("url").unwrap_or("about:blank")).await,
            "switch_tab" => {
                let activate = request["activate"].as_bool();
                self.switch_tab(text("target_id"), text("url"), activate)
                    .await
            }
            "close_tab" => self.close_tab(text("target_id")).await,
            "iframe_target" => self.iframe_target(text("url").unwrap_or_default()).await,
            other => Err(Failure::Runtime(format!("unknown request {other:?}"))),
        }
    }

    // --- connection ---

    fn ready(&self) -> Result<Option<Arc<Cdp>>, Failure> {
        let mut state = self.state();
        if state.lost {
            return Err(Failure::Lost);
        }
        state.used = true;
        Ok(state.cdp.clone().filter(|_| state.synced))
    }

    /// The browser connection, made on a cell's first browser command.
    pub(crate) async fn link(self: &Arc<Self>) -> Result<Arc<Cdp>, Failure> {
        if let Some(cdp) = self.ready()? {
            return Ok(cdp);
        }
        let _one = self.connecting.lock().await;
        if let Some(cdp) = self.ready()? {
            return Ok(cdp);
        }
        let connected = tokio::time::timeout(CONNECT, self.connect())
            .await
            .unwrap_or_else(|_| {
                Err(Failure::Browser(
                    "the browser is busy with another browser_* call; try again".into(),
                ))
            });
        // The actor words it so only when there is no browser, not when a page is stuck.
        self.state().unreachable =
            matches!(&connected, Err(Failure::Browser(text)) if text.starts_with(NO_BROWSER));
        connected
    }

    async fn connect(self: &Arc<Self>) -> Result<Arc<Cdp>, Failure> {
        // First, or a tab this cell's predecessor could not announce would be left behind.
        self.tell_actor().await;
        let adopt = !self.state().orphaned;
        let target = self
            .actor
            .debug_target(adopt)
            .await
            .map_err(|error| Failure::Browser(format!("{error:#}")))?;
        let known = {
            let state = self.state();
            let same = state.url == target.websocket_url;
            state.cdp.clone().filter(|cdp| same && !cdp.is_closed())
        };
        let own = target.browser != BrowserKind::Attached;
        let (cdp, new) = match known {
            Some(cdp) => (cdp, false),
            None => {
                let host: Weak<Self> = Arc::downgrade(self);
                let on_signal = move |signal| {
                    if let Some(host) = host.upgrade() {
                        host.on_signal(signal);
                    }
                };
                self.forget_browser(&target.websocket_url, target.browser);
                let cdp = Cdp::connect(&target.websocket_url, on_signal)
                    .await
                    .map_err(|error| Failure::Browser(format!("{NO_BROWSER}: {error}")))?;
                let cdp = Arc::new(cdp);
                {
                    let mut state = self.state();
                    state.cdp = Some(cdp.clone());
                    state.url = target.websocket_url;
                    state.kind = Some(target.browser);
                    state.focus_emulation = target.focus_emulation;
                }
                cdp.call(
                    None,
                    "Target.setDiscoverTargets",
                    json!({ "discover": true }),
                    STANDARD,
                )
                .await?;
                if own {
                    let params = json!({
                        "behavior": "allowAndName",
                        "downloadPath": self.downloads_dir,
                        "eventsEnabled": true,
                    });
                    if let Err(error) = cdp
                        .call(None, "Browser.setDownloadBehavior", params, OPTIONAL)
                        .await
                    {
                        tracing::warn!(?error, "downloads go where Chrome puts them");
                    }
                }
                (cdp, true)
            }
        };
        if let Some(tab) = target.target_id {
            let (moved, open) = {
                let mut state = self.state();
                // An unannounced tab of ours stays current: never silently continue in another one.
                let unannounced = state.current.is_some() && state.actor_tab != state.current;
                let moved = !unannounced && state.current.as_deref() != Some(tab.as_str());
                if moved {
                    state.actor_tab = Some(tab.clone());
                    state.tabs.entry(tab.clone()).or_default();
                }
                (moved, state.targets.contains_key(&tab))
            };
            if moved && open {
                self.switch(&cdp, &tab, new && own).await?;
            } else if moved {
                let mut state = self.state();
                state.current = Some(tab.clone());
                state.drop_tab(&tab);
            }
        }
        self.state().synced = true;
        Ok(cdp)
    }

    fn forget_browser(&self, url: &str, kind: BrowserKind) {
        let mut state = self.state();
        let before = std::mem::take(&mut *state);
        state.announced = before.announced;
        state.visited = before.visited;
        state.used = true;
        state.notices = before.notices;
        if before.url == url {
            // The same browser: its tabs are still there, only our sessions on them are gone.
            for (id, tab) in before.tabs {
                state.tabs.insert(
                    id,
                    Tab {
                        ours: tab.ours,
                        ..Tab::default()
                    },
                );
            }
            state.notices.push(
                "[Reconnected to the same browser: check the page state before retrying.]".into(),
            );
        } else if !before.url.is_empty() {
            let gone = match kind {
                BrowserKind::Own => "its tabs, logins and page state are gone",
                BrowserKind::Profile | BrowserKind::Attached => {
                    "the earlier tabs and page state are gone"
                }
            };
            state.notices.push(format!(
                "[The earlier browser ended and a new one is in use: {gone}. Python variables are kept.]"
            ));
        }
    }

    // --- after a cell ---

    /// Brings the other tools up to date with what cells did. Returns what the model must
    /// know: the tabs the policy reset, then a replaced browser and new downloads.
    pub async fn settle(&self) -> (Vec<String>, Vec<String>) {
        let cdp = {
            let state = self.state();
            state
                .cdp
                .clone()
                .filter(|cdp| state.used && !cdp.is_closed())
        };
        let mut resets = Vec::new();
        if let Some(cdp) = cdp {
            let bookkeeping = async {
                resets = self.sweep(&cdp).await;
                self.tell_actor().await;
            };
            if tokio::time::timeout(Duration::from_secs(4), bookkeeping)
                .await
                .is_err()
            {
                tracing::warn!("the browser was too slow to check after a cell");
            }
        }
        let mut state = self.state();
        let mut notices = std::mem::take(&mut state.notices);
        if !state.started.is_empty() {
            notices.push(format!(
                "[download started: {}; saved in {}]",
                std::mem::take(&mut state.started).join(", "),
                self.downloads_dir.display()
            ));
        }
        (resets, notices)
    }

    /// The browser in use, for the first call that used it and again when that changes.
    pub fn browser_note(&self) -> Option<String> {
        let mut state = self.state();
        let used = std::mem::take(&mut state.used);
        let note = state.kind.filter(|_| used).map(|kind| match kind {
            BrowserKind::Own => {
                "Browser: this server's own Chromium on a temp profile, not your Chrome."
            }
            BrowserKind::Profile => {
                "Browser: this server's own Chromium on the profile in BROWSER_USE_USER_DATA_DIR."
            }
            BrowserKind::Attached => "Browser: the Chrome at BROWSER_USE_CDP_URL.",
        })?;
        if state.announced == Some(note) {
            return None;
        }
        state.announced = Some(note);
        Some(note.to_owned())
    }

    /// Makes the other tools drive the REPL's current tab.
    pub(crate) async fn tell_actor(&self) {
        let (tab, closed, navigated) = {
            let mut state = self.state();
            let moved = state.actor_tab != state.current;
            if !moved && state.closed.is_empty() && state.navigated.is_empty() {
                return;
            }
            let navigated: Vec<_> = state.navigated.drain().collect();
            let closed = std::mem::take(&mut state.closed);
            (state.current.clone(), closed, navigated)
        };
        let told = self.actor.adopt_target(tab.clone(), closed, navigated);
        match tokio::time::timeout(Duration::from_secs(5), told).await {
            Ok(Ok(())) => self.state().actor_tab = tab,
            Ok(Err(error)) => {
                tracing::warn!(%error, "the browser_* tools did not follow the REPL's tab");
            }
            Err(_) => tracing::warn!("the browser_* tools are busy; they follow the REPL later"),
        }
    }
}
