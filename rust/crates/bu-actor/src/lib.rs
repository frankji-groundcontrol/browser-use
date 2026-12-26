//! Single-owner browser actor for serialized browser-use operations.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use anyhow::{anyhow, bail, Context, Result};
use bu_cdp::{
    require_full_url, BrowserPage, BrowserSession, Downloads, FileInput, PageState,
    SelectorMapElement, TabInfo, UrlPolicy,
};
use tokio::sync::{mpsc, oneshot};

mod current;
mod repl;

pub use bu_cdp::BrowserKind;
pub use bu_cdp::ScreenshotFormat;
pub use bu_cdp::SelectOptionOutcome;
pub use bu_cdp::TypeOutcome;
pub use bu_cdp::UploadOutcome;
pub use bu_cdp::UrlPolicy as BrowserUrlPolicy;
pub use bu_cdp::{has_inner_star, leads_to_app, refuse_app_url};
pub use repl::{attaches, DebugTarget, Driving};

const SESSION_ID: &str = "default";
/// Default backstop timeout for any single browser command, so a wedged renderer
/// (e.g. an `onclick` that spins forever) can't hang the whole actor. Overridable
/// via `BROWSER_USE_COMMAND_TIMEOUT_MS` (used by tests).
const DEFAULT_COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

fn command_timeout_from_env() -> std::time::Duration {
    std::env::var("BROWSER_USE_COMMAND_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(std::time::Duration::from_millis)
        .unwrap_or(DEFAULT_COMMAND_TIMEOUT)
}

/// Told once after a relaunch, because the caller would otherwise only see a blank
/// page or a missing element.
const RELAUNCHED: &str = "browser connection lost: the browser ended; a new one was started, \
    without the earlier tabs or any login outside a saved profile";
const REATTACHED: &str = "browser connection lost; connected again, and the tab in use may be a \
    different one";

type Reply<T> = oneshot::Sender<Result<T>>;

/// Browser state returned by the actor for `browser_get_state`.
#[derive(Debug)]
pub struct BrowserStateSnapshot {
    /// Current page metadata.
    pub page: PageState,
    /// Interactive elements from the latest selector-map snapshot.
    pub elements: Vec<SelectorMapElement>,
    /// Open browser tabs.
    pub tabs: Vec<TabInfo>,
    /// Optional screenshot bytes (JPEG: state captures feed vision prompts).
    pub screenshot: Option<Vec<u8>>,
    /// What happened on its own since the last report, one line each; see
    /// [`ActorHandle::take_notices`].
    pub notices: Vec<String>,
}

/// Handle used by callers to send serialized commands to the browser actor.
#[derive(Debug, Clone)]
pub struct ActorHandle {
    tx: mpsc::Sender<Command>,
    shutdown_tx: mpsc::UnboundedSender<Reply<bool>>,
    shared: repl::Shared,
}

/// Result of an index-based click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickOutcome {
    /// A normal element click was dispatched.
    Clicked,
    /// A link href was opened in a new tab.
    OpenedNewTab(String),
    /// `new_tab` was requested, but the element had no href.
    NewTabUnsupported,
    /// The mouse event went to this other element, which is in the place of the one asked for.
    TakenBy(String),
}

impl ActorHandle {
    /// Spawns a browser actor that lazily launches Chromium on first browser command.
    pub fn spawn() -> Self {
        Self::spawn_with_observer(None)
    }

    /// Spawns a browser actor and increments `launch_counter` for each Chromium launch.
    pub fn spawn_with_launch_counter(launch_counter: Arc<AtomicUsize>) -> Self {
        Self::spawn_with_observer(Some(launch_counter))
    }

    fn spawn_with_observer(launch_counter: Option<Arc<AtomicUsize>>) -> Self {
        let (tx, rx) = mpsc::channel(64);
        let (shutdown_tx, shutdown_rx) = mpsc::unbounded_channel();
        let actor = BrowserActor::new(launch_counter);
        let shared = actor.shared.clone();
        tokio::spawn(actor.run(rx, shutdown_rx));
        Self {
            tx,
            shutdown_tx,
            shared,
        }
    }

    /// Spawns an actor with an explicit per-command timeout (deterministic tests).
    #[cfg(feature = "live-chrome")]
    pub fn spawn_with_command_timeout(timeout: std::time::Duration) -> Self {
        let (tx, rx) = mpsc::channel(64);
        let (shutdown_tx, shutdown_rx) = mpsc::unbounded_channel();
        let mut actor = BrowserActor::new(None);
        actor.command_timeout = timeout;
        let shared = actor.shared.clone();
        tokio::spawn(actor.run(rx, shutdown_rx));
        Self {
            tx,
            shutdown_tx,
            shared,
        }
    }

    /// Changes the timeout after browser startup in live tests, avoiding a slow
    /// launch being mistaken for the renderer stall the test intends to create.
    #[cfg(feature = "live-chrome")]
    pub async fn set_command_timeout(&self, timeout: std::time::Duration) -> Result<()> {
        self.request(|reply| Command::SetCommandTimeout { timeout, reply })
            .await
    }

    /// Navigates the active (or a new) tab. `Ok(Some(status))` means the page
    /// committed but never finished loading; the DOM is still usable.
    pub async fn navigate(&self, url: String, new_tab: bool) -> Result<Option<String>> {
        self.request(|reply| Command::Navigate {
            url,
            new_tab,
            reply,
        })
        .await
    }

    /// Replaces the URL access policy and returns the previous one, so callers
    /// (e.g. the agent's per-run `allowed_domains`) can scope an override and
    /// restore it afterward.
    pub async fn set_policy(&self, policy: UrlPolicy) -> Result<UrlPolicy> {
        self.request(|reply| Command::SetPolicy { policy, reply })
            .await
    }

    /// Returns the current URL access policy.
    pub async fn get_policy(&self) -> Result<UrlPolicy> {
        self.request(|reply| Command::GetPolicy { reply }).await
    }

    /// Returns current page state and updates the stable selector cache.
    pub async fn get_state(&self, include_screenshot: bool) -> Result<BrowserStateSnapshot> {
        self.request(|reply| Command::GetState {
            include_screenshot,
            reply,
        })
        .await
    }

    /// Returns current page metadata without rebuilding the selector cache.
    pub async fn page_state(&self) -> Result<PageState> {
        self.request(|reply| Command::PageState { reply }).await
    }

    /// Returns, once, what happened on its own since the last call: dialogs that were
    /// accepted, tabs reset by the URL policy, a browser that had to be replaced.
    /// [`Self::get_state`] returns them in its snapshot instead.
    pub async fn take_notices(&self) -> Result<Vec<String>> {
        self.request(|reply| Command::TakeNotices { reply }).await
    }

    /// Clicks an element by the index from the last selector snapshot.
    pub async fn click(&self, index: usize, new_tab: bool) -> Result<ClickOutcome> {
        self.request(|reply| Command::Click {
            index,
            new_tab,
            reply,
        })
        .await
    }

    /// Clicks at viewport coordinates without resolving an element.
    pub async fn click_coordinates(&self, x: f64, y: f64) -> Result<()> {
        self.request(|reply| Command::ClickCoordinates { x, y, reply })
            .await
    }

    /// Types into an element by the index from the last selector snapshot.
    pub async fn type_text(&self, index: usize, text: String) -> Result<TypeOutcome> {
        self.request(|reply| Command::Type { index, text, reply })
            .await
    }

    /// Clicks viewport coordinates and types into the focused element. Returns
    /// whether that is a password field.
    pub async fn type_at_coordinates(
        &self,
        x: f64,
        y: f64,
        text: String,
        clear: bool,
    ) -> Result<bool> {
        self.request(|reply| Command::TypeAtCoordinates {
            x,
            y,
            text,
            clear,
            reply,
        })
        .await
    }

    /// Clicks viewport coordinates and pastes text via the clipboard. Returns whether
    /// a password field took it.
    pub async fn paste_at_coordinates(
        &self,
        x: f64,
        y: f64,
        text: String,
        clear: bool,
    ) -> Result<bool> {
        self.request(|reply| Command::PasteAtCoordinates {
            x,
            y,
            text,
            clear,
            reply,
        })
        .await
    }

    /// Dispatches a keyboard shortcut or single key press.
    pub async fn press_key(&self, key: String) -> Result<()> {
        self.request(|reply| Command::PressKey { key, reply }).await
    }

    /// Selects an option in a native `<select>` element (index from the last
    /// selector snapshot). Exactly one of `value`, `label`, or `option_index`
    /// should be `Some`; if more than one is provided, value takes precedence,
    /// then label, then option_index.
    pub async fn select_option(
        &self,
        index: usize,
        value: Option<String>,
        label: Option<String>,
        option_index: Option<usize>,
    ) -> Result<SelectOptionOutcome> {
        self.request(|reply| Command::SelectOption {
            index,
            value,
            label,
            option_index,
            reply,
        })
        .await
    }

    /// Puts local files on the file input with this index, else on the first match of
    /// `selector`. Relative paths start at this process's working directory.
    pub async fn upload_files(
        &self,
        index: Option<usize>,
        selector: Option<String>,
        paths: Vec<String>,
    ) -> Result<UploadOutcome> {
        self.request(|reply| Command::UploadFiles {
            index,
            selector,
            paths,
            reply,
        })
        .await
    }

    /// Scrolls the active page.
    pub async fn scroll(&self, direction: String) -> Result<()> {
        self.request(|reply| Command::Scroll { direction, reply })
            .await
    }

    /// Navigates back in the active page. `Ok(Some(status))` as in [`Self::navigate`].
    pub async fn go_back(&self) -> Result<Option<String>> {
        self.request(|reply| Command::GoBack { reply }).await
    }

    /// Captures a screenshot of the active page, shrunk so that neither side has more
    /// than `max_dim` pixels.
    pub async fn screenshot(
        &self,
        full_page: bool,
        format: ScreenshotFormat,
        max_dim: Option<u32>,
    ) -> Result<Vec<u8>> {
        self.request(|reply| Command::Screenshot {
            full_page,
            format,
            max_dim,
            reply,
        })
        .await
    }

    /// Sets the CSS viewport of the active page (0x0 clears the override). Returns the size in
    /// force.
    pub async fn set_viewport(&self, width: u32, height: u32, mobile: bool) -> Result<(u32, u32)> {
        self.request(|reply| Command::SetViewport {
            width,
            height,
            mobile,
            reply,
        })
        .await
    }

    /// Reads the browser clipboard as text.
    pub async fn read_clipboard(&self) -> Result<String> {
        self.request(|reply| Command::ReadClipboard { reply }).await
    }

    /// Returns HTML for the active page or a selected element.
    pub async fn get_html(&self, selector: Option<String>) -> Result<String> {
        self.request(|reply| Command::GetHtml { selector, reply })
            .await
    }

    /// Lists open tabs.
    pub async fn list_tabs(&self) -> Result<Vec<TabInfo>> {
        self.request(|reply| Command::ListTabs { reply }).await
    }

    /// Switches active tab.
    pub async fn switch_tab(&self, tab: String) -> Result<PageState> {
        self.request(|reply| Command::SwitchTab { tab, reply })
            .await
    }

    /// Closes a tab.
    pub async fn close_tab(&self, tab: String) -> Result<String> {
        self.request(|reply| Command::CloseTab { tab, reply }).await
    }

    /// Number of cached index -> node mappings. Test-only read seam: cache
    /// invalidation after a failed capture is otherwise unobservable from
    /// outside the actor, which is what left it untested.
    #[cfg(any(test, feature = "live-chrome"))]
    pub async fn selector_cache_len(&self) -> Result<usize> {
        self.request(|reply| Command::SelectorCacheLen { reply })
            .await
    }

    /// Lists active sessions. Stage 1 keeps the MVP single default session.
    pub async fn list_sessions(&self) -> Result<Option<String>> {
        self.request(|reply| Command::ListSessions { reply }).await
    }

    /// Closes one session by id.
    pub async fn close_session(&self, id: String) -> Result<bool> {
        self.request(|reply| Command::CloseSession { id, reply })
            .await
    }

    /// Closes all sessions.
    pub async fn close_all(&self) -> Result<bool> {
        self.request(|reply| Command::CloseAll { reply }).await
    }

    /// Stops the actor, cancelling a wedged command and bypassing queued work.
    /// Callers await owned-browser reaping before shutting down their runtime.
    pub async fn shutdown(&self) -> Result<bool> {
        let (reply, response) = oneshot::channel();
        self.shutdown_tx
            .send(reply)
            .map_err(|_| anyhow!("browser actor stopped"))?;
        response.await.context("browser actor dropped shutdown")?
    }

    /// Evaluates JavaScript in live Chrome tests without exposing an MCP tool.
    #[cfg(feature = "live-chrome")]
    pub async fn evaluate(&self, script: &str) -> Result<serde_json::Value> {
        self.request(|reply| Command::Evaluate {
            script: script.to_owned(),
            reply,
        })
        .await
    }

    async fn request<T>(&self, build: impl FnOnce(Reply<T>) -> Command) -> Result<T>
    where
        T: Send + 'static,
    {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(build(reply))
            .await
            .context("browser actor stopped")?;
        rx.await.context("browser actor dropped command")?
    }
}

enum Command {
    #[cfg(feature = "live-chrome")]
    SetCommandTimeout {
        timeout: std::time::Duration,
        reply: Reply<()>,
    },
    SetPolicy {
        policy: UrlPolicy,
        reply: Reply<UrlPolicy>,
    },
    GetPolicy {
        reply: Reply<UrlPolicy>,
    },
    DebugTarget {
        adopt: bool,
        reply: Reply<DebugTarget>,
    },
    AdoptTarget {
        target_id: Option<String>,
        closed: Vec<String>,
        navigated: Vec<String>,
        reply: Reply<()>,
    },
    Navigate {
        url: String,
        new_tab: bool,
        /// `Some(status)` when the page committed but never finished loading.
        reply: Reply<Option<String>>,
    },
    GetState {
        include_screenshot: bool,
        reply: Reply<BrowserStateSnapshot>,
    },
    PageState {
        reply: Reply<PageState>,
    },
    TakeNotices {
        reply: Reply<Vec<String>>,
    },
    Click {
        index: usize,
        new_tab: bool,
        reply: Reply<ClickOutcome>,
    },
    ClickCoordinates {
        x: f64,
        y: f64,
        reply: Reply<()>,
    },
    Type {
        index: usize,
        text: String,
        reply: Reply<TypeOutcome>,
    },
    TypeAtCoordinates {
        x: f64,
        y: f64,
        text: String,
        clear: bool,
        reply: Reply<bool>,
    },
    PasteAtCoordinates {
        x: f64,
        y: f64,
        text: String,
        clear: bool,
        reply: Reply<bool>,
    },
    PressKey {
        key: String,
        reply: Reply<()>,
    },
    SelectOption {
        index: usize,
        value: Option<String>,
        label: Option<String>,
        option_index: Option<usize>,
        reply: Reply<SelectOptionOutcome>,
    },
    UploadFiles {
        index: Option<usize>,
        selector: Option<String>,
        paths: Vec<String>,
        reply: Reply<UploadOutcome>,
    },
    Scroll {
        direction: String,
        reply: Reply<()>,
    },
    GoBack {
        reply: Reply<Option<String>>,
    },
    Screenshot {
        full_page: bool,
        format: ScreenshotFormat,
        max_dim: Option<u32>,
        reply: Reply<Vec<u8>>,
    },
    SetViewport {
        width: u32,
        height: u32,
        mobile: bool,
        reply: Reply<(u32, u32)>,
    },
    ReadClipboard {
        reply: Reply<String>,
    },
    GetHtml {
        selector: Option<String>,
        reply: Reply<String>,
    },
    ListTabs {
        reply: Reply<Vec<TabInfo>>,
    },
    SwitchTab {
        tab: String,
        reply: Reply<PageState>,
    },
    CloseTab {
        tab: String,
        reply: Reply<String>,
    },
    ListSessions {
        reply: Reply<Option<String>>,
    },
    CloseSession {
        id: String,
        reply: Reply<bool>,
    },
    CloseAll {
        reply: Reply<bool>,
    },
    #[cfg(feature = "live-chrome")]
    Evaluate {
        script: String,
        reply: Reply<serde_json::Value>,
    },
    #[cfg(any(test, feature = "live-chrome"))]
    SelectorCacheLen {
        reply: Reply<usize>,
    },
}

/// How long a state screenshot may take before the snapshot goes on without it.
/// Comfortably inside the per-command timeout, so a stalled capture is reported
/// as DOM-only state rather than killing the whole command.
const SCREENSHOT_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);

/// Runs a state screenshot, degrading a failure or a stall to `None`.
///
/// By the time this runs the DOM and tab list are already captured, so letting a
/// screenshot error propagate would discard a perfectly good snapshot — and a
/// screenshot that never returns would take the command down with it. The model
/// can still act on DOM-only state; it cannot act on no state at all.
async fn screenshot_or_none(
    budget: std::time::Duration,
    capture: impl std::future::Future<Output = Result<Vec<u8>>>,
) -> Option<Vec<u8>> {
    match tokio::time::timeout(budget, capture).await {
        Ok(Ok(png)) => Some(png),
        Ok(Err(error)) => {
            tracing::warn!(%error, "state screenshot failed; returning DOM-only state");
            None
        }
        Err(_) => {
            tracing::warn!("state screenshot stalled; returning DOM-only state");
            None
        }
    }
}

struct BrowserActor {
    session: Option<BrowserSession>,
    page: Option<BrowserPage>,
    /// Was the current tab until it closed during a cell, if no other has taken its place yet.
    closed: Option<BrowserPage>,
    /// Target ids of the tabs the caller switched to or sent input to.
    chosen: HashSet<String>,
    selector_cache: SelectorCache,
    launch_counter: Option<Arc<AtomicUsize>>,
    policy: UrlPolicy,
    command_timeout: std::time::Duration,
    shared: repl::Shared,
    /// The browser ended and there is no other one yet.
    ended: bool,
    /// What to say about a browser that was replaced, until it has been said.
    lost: Option<&'static str>,
    /// Made with the first browser launched here.
    downloads: Option<Downloads>,
}

impl BrowserActor {
    fn new(launch_counter: Option<Arc<AtomicUsize>>) -> Self {
        let policy = UrlPolicy::from_env();
        let shared = repl::Shared::default();
        shared.publish(&policy);
        warn_if_denylist_is_ignored(&policy);
        for warning in policy.warnings() {
            tracing::warn!("{warning}");
        }
        Self {
            session: None,
            page: None,
            closed: None,
            chosen: HashSet::new(),
            selector_cache: SelectorCache::default(),
            launch_counter,
            policy,
            command_timeout: command_timeout_from_env(),
            shared,
            ended: false,
            lost: None,
            downloads: None,
        }
    }

    async fn run(
        mut self,
        mut rx: mpsc::Receiver<Command>,
        mut shutdown: mpsc::UnboundedReceiver<Reply<bool>>,
    ) {
        loop {
            let command = tokio::select! {
                biased;
                Some(reply) = shutdown.recv() => {
                    rx.close();
                    let _ = reply.send(self.close_all().await);
                    return;
                }
                command = rx.recv() => match command { Some(command) => command, None => break },
            };
            let timeout = self.command_timeout;
            tokio::select! {
                biased;
                Some(reply) = shutdown.recv() => {
                    rx.close();
                    let _ = reply.send(self.close_all().await);
                    return;
                }
                result = tokio::time::timeout(timeout, self.dispatch(command)) => {
                    if result.is_err() {
                        self.selector_cache.clear();
                        tracing::warn!("browser command timed out; dropping it and continuing");
                    }
                    if let Some(session) = &self.session {
                        session.rest();
                    }
                }
            }
        }
        if let Err(error) = self.close_all().await {
            tracing::warn!(%error, "failed to close browser on actor shutdown");
        }
    }

    async fn dispatch(&mut self, command: Command) {
        match command {
            #[cfg(feature = "live-chrome")]
            Command::SetCommandTimeout { timeout, reply } => {
                self.command_timeout = timeout;
                let _ = reply.send(Ok(()));
            }
            Command::SetPolicy { policy, reply } => {
                self.shared.publish(&policy);
                warn_if_denylist_is_ignored(&policy);
                let previous = std::mem::replace(&mut self.policy, policy.clone());
                if let Some(session) = &self.session {
                    session.set_policy(policy).await;
                }
                let _ = reply.send(Ok(previous));
            }
            Command::GetPolicy { reply } => {
                let _ = reply.send(Ok(self.policy.clone()));
            }
            Command::DebugTarget { adopt, reply } => {
                let _ = reply.send(self.debug_target(adopt).await);
            }
            Command::AdoptTarget {
                target_id,
                closed,
                navigated,
                reply,
            } => {
                let _ = reply.send(self.adopt_target(target_id, &closed, &navigated).await);
            }
            #[cfg(any(test, feature = "live-chrome"))]
            Command::SelectorCacheLen { reply } => {
                let _ = reply.send(Ok(self.selector_cache.len()));
            }
            Command::Navigate {
                url,
                new_tab,
                reply,
            } => {
                let _ = reply.send(self.navigate(&url, new_tab).await);
            }
            Command::GetState {
                include_screenshot,
                reply,
            } => {
                let _ = reply.send(self.get_state(include_screenshot).await);
            }
            Command::PageState { reply } => {
                let _ = reply.send(self.page_state().await);
            }
            Command::TakeNotices { reply } => {
                // A caller that gave up would take them along; the next one still wants them.
                if !reply.is_closed() {
                    // Or the caller has to make sense of a command that its end cut short.
                    if self.page.is_some() {
                        let _ = self.note_closed_tab().await;
                    }
                }
                // That can take longer than the caller waits.
                if !reply.is_closed() {
                    let _ = reply.send(Ok(self.take_notices()));
                }
            }
            Command::Click {
                index,
                new_tab,
                reply,
            } => {
                let _ = reply.send(self.click(index, new_tab).await);
            }
            Command::ClickCoordinates { x, y, reply } => {
                let result =
                    async { self.tab_for_input().await?.click_coordinates(x, y).await }.await;
                let _ = reply.send(result);
            }
            Command::Type { index, text, reply } => {
                let _ = reply.send(self.type_text(index, &text).await);
            }
            Command::TypeAtCoordinates {
                x,
                y,
                text,
                clear,
                reply,
            } => {
                let result = async {
                    self.tab_for_input()
                        .await?
                        .type_at_coordinates(x, y, &text, clear)
                        .await
                }
                .await;
                let _ = reply.send(result);
            }
            Command::PasteAtCoordinates {
                x,
                y,
                text,
                clear,
                reply,
            } => {
                let result = async {
                    self.tab_for_input()
                        .await?
                        .paste_at_coordinates(x, y, &text, clear)
                        .await
                }
                .await;
                let _ = reply.send(result);
            }
            Command::PressKey { key, reply } => {
                let result = async { self.tab_for_input().await?.press_key(&key).await }.await;
                let _ = reply.send(result);
            }
            Command::SelectOption {
                index,
                value,
                label,
                option_index,
                reply,
            } => {
                let _ = reply.send(self.select_option(index, value, label, option_index).await);
            }
            Command::UploadFiles {
                index,
                selector,
                paths,
                reply,
            } => {
                let _ = reply.send(self.upload_files(index, selector.as_deref(), &paths).await);
            }
            Command::Scroll { direction, reply } => {
                let result =
                    async { self.guard_active_url().await?.scroll(&direction).await }.await;
                let _ = reply.send(result);
            }
            Command::GoBack { reply } => {
                let _ = reply.send(self.go_back().await);
            }
            Command::Screenshot {
                full_page,
                format,
                max_dim,
                reply,
            } => {
                let _ = reply.send(self.screenshot(full_page, format, max_dim).await);
            }
            Command::SetViewport {
                width,
                height,
                mobile,
                reply,
            } => {
                let _ = reply.send(self.set_viewport(width, height, mobile).await);
            }
            Command::ReadClipboard { reply } => {
                let _ = reply.send(self.read_clipboard().await);
            }
            Command::GetHtml { selector, reply } => {
                let _ = reply.send(self.get_html(selector.as_deref()).await);
            }
            Command::ListTabs { reply } => {
                let _ = reply.send(self.list_tabs().await);
            }
            Command::SwitchTab { tab, reply } => {
                let _ = reply.send(self.switch_tab(&tab).await);
            }
            Command::CloseTab { tab, reply } => {
                let _ = reply.send(self.close_tab(&tab).await);
            }
            Command::ListSessions { reply } => {
                let _ = reply.send(self.list_sessions().await);
            }
            Command::CloseSession { id, reply } => {
                let _ = reply.send(self.close_session(&id).await);
            }
            Command::CloseAll { reply } => {
                let _ = reply.send(self.close_all().await);
            }
            #[cfg(feature = "live-chrome")]
            Command::Evaluate { script, reply } => {
                let _ = reply.send(self.evaluate(&script).await);
            }
        }
    }

    /// Navigates back and invalidates the selector cache (the document changed).
    async fn go_back(&mut self) -> Result<Option<String>> {
        let page = self.unjudged_tab_for_input().await?;
        // A page that a click asked for is not in the history until it arrives, and going back would
        // skip the page with the link. Until then the tab answers no script.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            page.query_selector_exists("html"),
        )
        .await;
        let [shown, previous] = page.history_urls().await?;
        let shown = shown.context("cannot verify active page URL")?;
        // Empty until the first page of a new tab arrives.
        if !shown.is_empty() {
            self.guard_url(&page, &shown).await?;
        }
        if let Some(url) = previous {
            self.ensure_url_allowed(&url)?;
        }
        let loading_status = page.go_back().await?;
        // The page may redirect as it comes back; reset it if so.
        self.guard_page_url(&page).await?;
        Ok(loading_status)
    }

    /// Returns current page metadata, resetting a disallowed active page first.
    async fn page_state(&mut self) -> Result<PageState> {
        self.guard_active_url().await?.state().await
    }

    async fn navigate(&mut self, url: &str, new_tab: bool) -> Result<Option<String>> {
        require_full_url(url)?;
        // Enforcement point #1: block disallowed targets before navigating.
        self.ensure_url_allowed(url)?;
        let new_tab = new_tab || self.is_users_page().await?;
        let before = self.page.clone();
        let page = if new_tab {
            self.new_active_page().await?
        } else {
            self.active_page().await?
        };
        let new_target = new_tab.then(|| page.target_id());
        let loading_status = match page.navigate(url).await {
            Ok(status) => status,
            Err(error) => {
                if let Some(target) = new_target {
                    if let Some(session) = self.session.as_ref() {
                        let _ = session.close_tab(&target).await;
                    }
                    self.page = before;
                }
                return Err(error);
            }
        };
        // Enforcement point #2: a page that came without a request, or in a tab
        // that the session does not guard.
        self.guard_page_url(&page).await?;
        Ok(loading_status)
    }

    /// Whether the tab to act on belongs to the user of an attached browser and the agent has neither
    /// switched to it nor used it. Their page may hold something half written.
    async fn is_users_page(&mut self) -> Result<bool> {
        let guard = self.active_session().await?.nav_guard();
        let tab = self.page.as_ref().map(BrowserPage::target_id);
        let tab = tab.unwrap_or_default();
        Ok(!guard.holds(&tab) && !self.chosen.contains(&tab))
    }

    fn ensure_url_allowed(&self, url: &str) -> Result<()> {
        match self.policy.blocked(url) {
            Some(why) => Err(anyhow!("navigation blocked by security policy: {why}")),
            None => Ok(()),
        }
    }

    /// Resolve even the first attached tab before checking policy. Unreadable
    /// state is not proof of permission, and a denied action never resumes after
    /// resetting the tab; the caller must request a new observation.
    async fn guard_active_url(&mut self) -> Result<BrowserPage> {
        let page = self.active_page().await?;
        self.guard_page_url(&page).await?;
        Ok(page)
    }

    async fn guard_page_url(&mut self, page: &BrowserPage) -> Result<()> {
        if self.policy.is_unrestricted() {
            return Ok(());
        }
        let state = page
            .state()
            .await
            .context("cannot verify active page URL")?;
        self.guard_url(page, &state.url).await
    }

    /// Fails when `page` shows a forbidden `url`, and resets it if it is ours.
    async fn guard_url(&self, page: &BrowserPage, url: &str) -> Result<()> {
        let Some(why) = self.policy.blocked(url) else {
            return Ok(());
        };
        // Blanking a tab its user opened would lose what they had there.
        if !self.opened_tab(page).await? {
            bail!(
                "active page blocked by security policy: {why}. The tab shows it: browser-use did \
                 not open this tab, so it was left as it is; open an allowed URL in a new tab"
            );
        }
        page.navigate("about:blank")
            .await
            .context("security policy denied page; failed to reset it")?;
        bail!("active page blocked by security policy: {why}; reset to about:blank")
    }

    async fn opened_tab(&self, page: &BrowserPage) -> Result<bool> {
        match &self.session {
            Some(session) => session.opened_tab(&page.target_id()).await,
            None => Ok(false),
        }
    }

    fn take_notices(&mut self) -> Vec<String> {
        let mut notices: Vec<String> = self.lost.take().map(str::to_owned).into_iter().collect();
        if let Some(session) = &self.session {
            notices.extend(session.take_notices());
        }
        if let Some(downloads) = &self.downloads {
            notices.extend(downloads.take_notices());
        }
        notices
    }

    async fn get_state(&mut self, include_screenshot: bool) -> Result<BrowserStateSnapshot> {
        let page = self.guard_active_url().await?;
        // Drop the document's mapping up front and repopulate it only on a verified
        // capture. Clearing here rather than in an error branch means EVERY way this
        // can fail -- CDP error, or the command being cancelled mid-flight on the
        // actor timeout, which never runs an error branch at all -- leaves no
        // stale index behind for a later click/type. Safe because the actor owns
        // the browser exclusively, so nothing observes the empty window.
        let document = page.document_id().await?;
        self.selector_cache.replace(&document, &[]);
        let state = page.state().await?;
        let elements = page.selector_map().await?;
        let tabs = self.tabs().await?;
        let screenshot = if include_screenshot {
            screenshot_or_none(
                SCREENSHOT_BUDGET,
                page.screenshot_image(false, ScreenshotFormat::Jpeg, None),
            )
            .await
        } else {
            None
        };
        self.selector_cache.replace(&document, &elements);

        Ok(BrowserStateSnapshot {
            page: state,
            elements,
            tabs,
            screenshot,
            notices: self.take_notices(),
        })
    }

    async fn click(&mut self, index: usize, new_tab: bool) -> Result<ClickOutcome> {
        let page = self.tab_for_input().await?;
        let Seen {
            backend_node_id,
            href,
        } = self.element(&page, index).await?;
        self.guard_page_url(&page).await?;

        if new_tab {
            if let Some(href) = href {
                let url = page.resolve_url(&href).await?;
                // Enforcement point #3: block disallowed new-tab targets.
                self.ensure_url_allowed(&url)?;
                self.navigate(&url, true).await?;
                return Ok(ClickOutcome::OpenedNewTab(url));
            }
        }

        Ok(match page.click_backend_node_id(backend_node_id).await? {
            Some(taker) => ClickOutcome::TakenBy(taker),
            None if new_tab => ClickOutcome::NewTabUnsupported,
            None => ClickOutcome::Clicked,
        })
    }

    async fn type_text(&mut self, index: usize, text: &str) -> Result<TypeOutcome> {
        let page = self.tab_for_input().await?;
        let backend_node_id = self.element(&page, index).await?.backend_node_id;
        self.guard_page_url(&page).await?;
        if let Some(done) = page.replace_field(backend_node_id, text).await? {
            return Ok(done);
        }
        self.guard_page_url(&page).await?;
        page.type_into_backend_node_id(backend_node_id, text).await
    }

    async fn select_option(
        &mut self,
        index: usize,
        value: Option<String>,
        label: Option<String>,
        option_index: Option<usize>,
    ) -> Result<SelectOptionOutcome> {
        let page = self.tab_for_input().await?;
        let backend_node_id = self.element(&page, index).await?.backend_node_id;
        self.guard_page_url(&page).await?;
        page.select_option_backend_node_id(
            backend_node_id,
            value.as_deref(),
            label.as_deref(),
            option_index,
        )
        .await
    }

    async fn upload_files(
        &mut self,
        index: Option<usize>,
        selector: Option<&str>,
        paths: &[String],
    ) -> Result<UploadOutcome> {
        let page = self.tab_for_input().await?;
        let input = match (index, selector) {
            (Some(index), _) => FileInput::Node(self.element(&page, index).await?.backend_node_id),
            (None, Some(selector)) => FileInput::Selector(selector),
            (None, None) => bail!("an upload needs an index or a selector"),
        };
        self.guard_page_url(&page).await?;
        page.upload_files(input, paths).await
    }

    async fn screenshot(
        &mut self,
        full_page: bool,
        format: ScreenshotFormat,
        max_dim: Option<u32>,
    ) -> Result<Vec<u8>> {
        self.guard_active_url()
            .await?
            .screenshot_image(full_page, format, max_dim)
            .await
    }

    async fn read_clipboard(&mut self) -> Result<String> {
        self.guard_active_url().await?.read_clipboard().await
    }

    async fn set_viewport(&mut self, width: u32, height: u32, mobile: bool) -> Result<(u32, u32)> {
        self.guard_active_url()
            .await?
            .set_viewport(width, height, mobile)
            .await
    }

    async fn get_html(&mut self, selector: Option<&str>) -> Result<String> {
        let page = self.guard_active_url().await?;
        if let Some(selector) = selector {
            let exists = page.query_selector_exists(selector).await?;
            if !exists {
                return Ok(format!("No element found for selector: {selector}"));
            }
        }
        page.html(selector).await
    }

    async fn tabs(&mut self) -> Result<Vec<TabInfo>> {
        let Some(session) = self.session.as_ref() else {
            return Ok(Vec::new());
        };
        let tabs = session.tabs(self.page.as_ref()).await?;
        if self.policy.is_unrestricted() {
            return Ok(tabs);
        }
        let mut allowed = Vec::with_capacity(tabs.len());
        for mut tab in tabs {
            // Empty until the first page of a tab arrives.
            if let Some(why) = self
                .policy
                .blocked(&tab.url)
                .filter(|_| !tab.url.is_empty())
            {
                // Someone else's tab: leave it alone, and leave its URL and title out.
                if !session.opened_tab(&tab.target_id).await? {
                    continue;
                }
                // Ours, a popup for example: it would keep running with its cookies.
                let reset = async {
                    let page = session.tab(&tab.target_id).await?;
                    page.navigate("about:blank").await
                };
                if let Err(error) = reset.await {
                    let error: String = format!("{error:#}").chars().take(100).collect();
                    session.note(format!(
                        "[{why}. Tab {} shows it and could not be reset ({error}); close it]",
                        tab.id
                    ));
                    continue;
                }
                session.note(format!(
                    "[{why}. Tab {} showed it; browser-use navigated that tab to about:blank]",
                    tab.id
                ));
                tab.url = "about:blank".to_owned();
                tab.title.clear();
            }
            allowed.push(tab);
        }
        Ok(allowed)
    }

    async fn switch_tab(&mut self, tab: &str) -> Result<PageState> {
        let session = self.active_session().await?;
        let page = session.tab(tab).await?;
        session.drive(&page)?;
        // A refused tab does not become the active one.
        self.guard_page_url(&page).await?;
        page.activate()
            .await
            .with_context(|| format!("failed to activate tab {tab}"))?;
        self.page = Some(page.clone());
        self.chosen.insert(page.target_id());
        page.state().await
    }

    async fn close_tab(&mut self, tab: &str) -> Result<String> {
        let active_target = self.page.as_ref().map(BrowserPage::target_id);
        self.active_session().await?;
        let chosen = self.chosen.clone();
        let session = self.session.as_ref().context("the browser is gone")?;
        let closed_target = session.close_tab(tab).await?;

        // Only re-point the active tab if the tab we closed WAS the active one
        // (exact target-id match, not a suffix collision).
        if active_target.as_deref() == Some(closed_target.as_str()) {
            self.page = match self.page.take() {
                // The first tab there is one of its user.
                Some(closed) if session.is_attached() => {
                    session.tab_after(&closed, &chosen).await.ok()
                }
                _ => session.switch_tab("0").await.ok(),
            };
        } else {
            self.note_closed_tab().await?;
        }

        let Some(session) = &self.session else {
            return Ok(String::new());
        };
        // Reset a disallowed active page before returning its URL.
        let current_url = match self.page.clone() {
            Some(page) if session.drive(&page).is_ok() => {
                self.guard_page_url(&page).await?;
                page.state()
                    .await
                    .map(|state| state.url)
                    .unwrap_or_default()
            }
            _ => String::new(),
        };
        Ok(current_url)
    }

    async fn list_sessions(&mut self) -> Result<Option<String>> {
        if self.session.is_none() || (self.page.is_none() && self.closed.is_none()) {
            return Ok(None);
        }
        // Reset a disallowed active page before surfacing its URL.
        let page = self.guard_active_url().await?;
        Ok(Some(
            page.state()
                .await
                .map(|state| state.url)
                .unwrap_or_default(),
        ))
    }

    async fn close_session(&mut self, id: &str) -> Result<bool> {
        if id != SESSION_ID {
            return Ok(false);
        }
        self.close_all().await
    }

    async fn close_all(&mut self) -> Result<bool> {
        (self.page, self.closed) = (None, None);
        let closed = match self.session.take() {
            Some(session) => session.close().await.map(|()| true),
            None => Ok(false),
        };
        // An empty one was never named to anybody.
        if self
            .downloads
            .as_ref()
            .is_some_and(Downloads::remove_if_empty)
        {
            self.downloads = None;
        }
        closed
    }

    #[cfg(feature = "live-chrome")]
    async fn evaluate(&mut self, script: &str) -> Result<serde_json::Value> {
        self.guard_active_url().await?.evaluate_json(script).await
    }

    /// The element an index named in the last snapshot of this document, never another one that has
    /// taken its place in the numbering. A document nobody has looked at is numbered now.
    async fn element(&mut self, page: &BrowserPage, index: usize) -> Result<Seen> {
        let document = page.document_id().await?;
        if self.selector_cache.of(&document).is_none() {
            // The index belonged to a page that went away with its browser.
            if let Some(lost) = self.lost.take() {
                bail!(lost);
            }
            let elements = page.selector_map().await?;
            self.selector_cache.replace(&document, &elements);
        }
        let known = self.selector_cache.of(&document);
        let element = known.and_then(|known| known.get(&index)).cloned();
        let element = element.with_context(|| {
            format!("interactive element index {index} not found; call browser_get_state again")
        })?;
        if !page.holds_node(element.backend_node_id).await {
            bail!("element {index} is no longer on the page; call browser_get_state again");
        }
        Ok(element)
    }

    /// The active tab, for a command that acts on it.
    async fn active_page(&mut self) -> Result<BrowserPage> {
        let page = self.active_tab().await?;
        if let Some(session) = &self.session {
            session.drive(&page)?;
        }
        Ok(page)
    }

    async fn new_active_page(&mut self) -> Result<BrowserPage> {
        let session = self.active_session().await?;
        let page = session.new_page().await?;
        self.page = Some(page.clone());
        Ok(page)
    }

    async fn active_session(&mut self) -> Result<&BrowserSession> {
        let connected = match self.session.as_ref() {
            Some(session) => session.check_connection().await,
            None => false,
        };
        if connected {
            return Ok(self.session.as_ref().expect("session checked above"));
        }

        if self.session.take().is_some() {
            tracing::warn!("browser session is unhealthy; dropping it before relaunch");
            self.ended = true;
        }
        let before = self.page.take().map(|page| page.target_id());
        self.closed = None;

        if let Some(counter) = &self.launch_counter {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        let session = BrowserSession::launch_from_env().await?;
        session.set_policy(self.policy.clone()).await;
        let mut downloads = None;
        if !session.is_attached() {
            let own = match &mut self.downloads {
                Some(own) => own,
                none => none.insert(Downloads::create()?),
            };
            session.save_downloads(own).await?;
            downloads = Some(own.clone());
        }
        self.shared.watch(&session, downloads);
        if std::mem::take(&mut self.ended) {
            self.lost = Some(match session.is_attached() {
                true => REATTACHED,
                false => RELAUNCHED,
            });
        }
        // Not whatever tab comes first in a browser that somebody else uses.
        if let Some(tab) = before.filter(|_| session.is_attached()) {
            self.page = Some(match session.tab(&tab).await {
                Ok(page) => page,
                Err(_) => session.new_page().await?,
            });
        }
        Ok(self.session.insert(session))
    }
}

fn warn_if_denylist_is_ignored(policy: &UrlPolicy) {
    if !policy.allowed_domains.is_empty() && !policy.prohibited_domains.is_empty() {
        tracing::warn!("prohibited_domains is ignored because allowed_domains is set");
    }
}

/// What the indexes meant in the last snapshot of each document, newest last. An index is never
/// looked up in a later state of its document: it could hit an element the client did not mean.
#[derive(Default)]
struct SelectorCache(Vec<(String, HashMap<usize, Seen>)>);

/// Documents remembered: those of the tabs a client goes back and forth between.
const MAX_DOCUMENTS: usize = 20;

#[derive(Clone)]
struct Seen {
    backend_node_id: i64,
    href: Option<String>,
}

impl SelectorCache {
    fn replace(&mut self, document: &str, elements: &[SelectorMapElement]) {
        self.0.retain(|(known, _)| known != document);
        if self.0.len() == MAX_DOCUMENTS {
            self.0.remove(0);
        }
        let seen = |element: &SelectorMapElement| Seen {
            backend_node_id: element.backend_node_id_value(),
            href: element.href.clone(),
        };
        let elements = elements
            .iter()
            .map(|element| (element.index, seen(element)));
        self.0.push((document.to_owned(), elements.collect()));
    }

    fn of(&self, document: &str) -> Option<&HashMap<usize, Seen>> {
        let mut documents = self.0.iter();
        documents.find_map(|(known, elements)| (known == document).then_some(elements))
    }

    /// Forgets the elements but not that the documents were numbered.
    fn clear(&mut self) {
        self.0.iter_mut().for_each(|(_, elements)| elements.clear());
    }

    #[cfg(any(test, feature = "live-chrome"))]
    fn len(&self) -> usize {
        self.0.iter().map(|(_, elements)| elements.len()).sum()
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "live-chrome"))]
mod policy_tests;
