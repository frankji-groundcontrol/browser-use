//! Thin Chromium DevTools Protocol wrapper for the first Rust browser tools.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use anyhow::{anyhow, bail, Context, Result};
use chromiumoxide::{
    browser::{Browser, BrowserConfig},
    cdp::browser_protocol::{
        accessibility::GetFullAxTreeParams,
        browser::{GrantPermissionsParams, PermissionType, ResetPermissionsParams},
        dom::{
            BackendNodeId, FocusParams, GetContentQuadsParams, GetDocumentParams, ResolveNodeParams,
        },
        dom_debugger::GetEventListenersParams,
        dom_snapshot::CaptureSnapshotParams,
        emulation::{
            ClearDeviceMetricsOverrideParams, SetDeviceMetricsOverrideParams,
            SetFocusEmulationEnabledParams,
        },
        input::{
            DispatchKeyEventParams, DispatchKeyEventType, DispatchMouseEventParams,
            DispatchMouseEventType, InsertTextParams, MouseButton,
        },
        page::{BringToFrontParams, CaptureScreenshotFormat, StopLoadingParams},
    },
    cdp::js_protocol::runtime::{CallFunctionOnParams, EvaluateParams, ReleaseObjectParams},
    handler::Handler,
    js::EvaluationResult,
    page::Page,
    page::ScreenshotParams,
};
use futures_util::StreamExt;
use tokio::{sync::Mutex, task::JoinHandle};

mod discovery;
mod dom;
mod geometry;
mod input;
mod keys;
mod repl;
mod security;

use geometry::Rect;
use keys::{editing_command_events, plan_key_press, KeyEvent, KeyPhase};

pub use repl::BrowserKind;
pub use security::UrlPolicy;

/// Above this many visible nodes, skip the per-node JS click-listener probe in
/// `selector_map` to keep `get_state` responsive on very large pages.
const MAX_LISTENER_PROBE_NODES: usize = 500;

/// Match Browser Use's default action settle time so a follow-up command does
/// not race menus and SPA updates mounted by the click handler.
const POST_CLICK_SETTLE_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

mod devtools;
use devtools::devtools_websocket_url;

use discovery::{
    cdp_url_from_env, chromium_path_from_env, find_playwright_chromium, headless_from_env,
    unique_user_data_dir, user_data_dir_from_env,
};
use dom::{
    apply_bounding_box_containment_filter, apply_paint_order_occlusion_filter,
    collect_enhanced_dom_nodes, collect_interactive_elements, is_click_like_event, merge_ax_tree,
    merge_snapshot, visible_backend_node_ids, SelectorMapCandidate, REQUIRED_COMPUTED_STYLES,
};

/// Browser launch options used by the thin CDP session wrapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserLaunchOptions {
    /// Whether Chromium should run headless.
    pub headless: bool,
    /// Explicit opt-in to disabling Chromium's web security for local launches.
    pub disable_security: bool,
    /// Optional Chromium executable path. If omitted, Browser Use discovery is used.
    pub executable_path: Option<PathBuf>,
    /// Profile directory to reuse across runs. `None` means a throwaway profile
    /// that is deleted on close, so no login survives; set this to keep cookies.
    pub user_data_dir: Option<PathBuf>,
    /// DevTools endpoint of an already-running Chromium to attach to instead of
    /// launching one. Takes precedence over `user_data_dir`.
    pub cdp_url: Option<String>,
}

impl BrowserLaunchOptions {
    /// Builds launch options from Browser Use environment variables.
    pub fn from_env() -> Self {
        Self {
            headless: headless_from_env(),
            disable_security: UrlPolicy::from_env().disable_security,
            executable_path: chromium_path_from_env(),
            user_data_dir: user_data_dir_from_env(),
            cdp_url: cdp_url_from_env(),
        }
    }
}

impl Default for BrowserLaunchOptions {
    fn default() -> Self {
        Self {
            headless: true,
            disable_security: false,
            executable_path: None,
            user_data_dir: None,
            cdp_url: None,
        }
    }
}

/// Screenshot encoding. JPEG is the default: Chromium encodes both natively,
/// and screenshots flow inline to MCP clients and vision prompts as base64,
/// where PNG of a web page is routinely 5-10x the bytes for no legibility
/// gain. PNG stays available for lossless captures (pixel diffing, assets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenshotFormat {
    /// Lossy JPEG at quality 85 — keeps small text readable.
    #[default]
    Jpeg,
    /// Lossless PNG.
    Png,
}

impl ScreenshotFormat {
    /// Parses the MCP tool argument; unknown values are an explicit error so a
    /// typo ("jpg2000") fails loudly instead of silently picking a default.
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" => Some(Self::Jpeg),
            "png" => Some(Self::Png),
            _ => None,
        }
    }

    /// The image MIME type for content blocks and data URLs.
    pub fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
        }
    }
}

/// Current page metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageState {
    /// Current page URL.
    pub url: String,
    /// Current page title.
    pub title: String,
}

/// Metadata for an open browser tab/page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabInfo {
    /// Browser Use short tab id, matching the Python MCP server convention.
    pub id: String,
    /// Full Chromium target id.
    pub target_id: String,
    /// Current page URL.
    pub url: String,
    /// Current page title.
    pub title: String,
    /// Whether this tab is the active MCP tab.
    pub active: bool,
}

/// One interactive element in the current live DOM selector map.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectorMapElement {
    /// Stable only for the current selector-map snapshot.
    pub index: usize,
    /// Chromium backend node id used for follow-up DOM operations.
    pub backend_node_id: BackendNodeId,
    /// Lowercase tag name.
    pub tag: String,
    /// Short label or visible descendant text.
    pub text: String,
    /// Raw href attribute for anchor-like elements, if present.
    pub href: Option<String>,
    /// Center X coordinate in CSS pixels relative to the viewport.
    pub x: f64,
    /// Center Y coordinate in CSS pixels relative to the viewport.
    pub y: f64,
    /// Live text a form field currently holds, which the `value` attribute misses
    /// once JavaScript, autofill, or a framework has filled it. `None` for
    /// non-text controls, and always `None` for password, file, hidden, payment,
    /// and one-time-code fields, whose values are never captured. That includes a
    /// field whose `name`, `id`, `placeholder` or `aria-label` reads like a
    /// password, and one that looked sensitive earlier on the same page, such as
    /// a password input a reveal toggle has since turned into `type="text"`.
    pub value: Option<String>,
    /// Live checked state of a checkbox or radio. `None` for everything else.
    pub checked: Option<bool>,
}

impl SelectorMapElement {
    /// Returns the raw CDP backend node id.
    pub fn backend_node_id_value(&self) -> i64 {
        *self.backend_node_id.inner()
    }
}

/// Outcome of selecting an option in a native `<select>` element.
///
/// Native `<select>` dropdowns cannot be operated by synthetic mouse clicks
/// under CDP (the popup never opens — the gesture flag isn't satisfied), so
/// `select_option_backend_node_id` focuses the element and sets its value
/// through the DOM property + dispatched `input`/`change` events. This mirrors
/// what `clear_backend_node_id`/`type_into_backend_node_id` already do after
/// mutating a controlled input, and what the Python watchdog's select handler
/// (`default_action_watchdog.py`) does for selects.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectOptionOutcome {
    /// Whether an option was successfully selected and the value stuck.
    pub selected: bool,
    /// The `value` attribute of the selected `<option>`.
    pub value: String,
    /// The visible label text of the selected `<option>`.
    pub label: String,
}

/// A launched Chromium session.
#[derive(Debug)]
pub struct BrowserSession {
    browser: Arc<Mutex<Browser>>,
    handler_task: JoinHandle<()>,
    healthy: Arc<AtomicBool>,
    /// Set only for a throwaway profile WE created, which is ours to delete. A
    /// user-supplied profile holds their logins and must survive. The held lock
    /// file marks it live so a concurrent session's startup sweep skips it; the
    /// OS releases it even if this process is killed.
    scratch_user_data_dir: Option<(PathBuf, std::fs::File)>,
    /// True when attached to a browser someone else launched: it is not ours to
    /// close, and killing it would take their windows down with it.
    attached: bool,
    /// Whether pages we drive get focus emulation; see [`wants_focus_emulation`].
    focus_emulation: bool,
    /// Backend node ids that have looked sensitive in an earlier snapshot, per
    /// target; see [`dom::merge_snapshot`].
    sensitive_nodes: SensitiveNodes,
}

/// Shared by a session and every page handle it hands out, so the memory
/// survives a tab switch that builds a fresh handle.
type SensitiveNodes = Arc<std::sync::Mutex<HashMap<String, HashSet<i64>>>>;

impl BrowserSession {
    /// Launches Chromium with default headless options.
    pub async fn launch_headless() -> Result<Self> {
        Self::launch_with_options(BrowserLaunchOptions::default()).await
    }

    /// Launches Chromium using `BROWSER_USE_HEADLESS` and executable discovery.
    pub async fn launch_from_env() -> Result<Self> {
        Self::launch_with_options(BrowserLaunchOptions::from_env()).await
    }

    /// Launches Chromium using explicit options, or attaches to a running one.
    pub async fn launch_with_options(options: BrowserLaunchOptions) -> Result<Self> {
        if let Some(cdp_url) = options.cdp_url.as_deref() {
            return Self::attach(cdp_url).await;
        }

        let executable_path = options.executable_path.or_else(find_playwright_chromium);

        // A caller-supplied profile is theirs: reuse it and never delete it, so
        // cookies (and therefore logins) survive across runs. Otherwise take a
        // throwaway dir that Drop cleans up.
        let (user_data_dir, scratch_user_data_dir) = match options.user_data_dir {
            Some(dir) => {
                fs::create_dir_all(&dir).with_context(|| {
                    format!("failed to create Chromium user data dir {}", dir.display())
                })?;
                (dir, None)
            }
            None => {
                let (dir, lock) = unique_user_data_dir()?;
                (dir.clone(), Some((dir, lock)))
            }
        };

        let mut config = BrowserConfig::builder()
            .user_data_dir(&user_data_dir)
            .no_sandbox()
            .arg("--disable-dev-shm-usage");

        if options.disable_security {
            config = config.args([
                "--disable-site-isolation-trials",
                "--disable-web-security",
                // Preserve Chromiumoxide 0.7's default when replacing this switch.
                "--disable-features=TranslateUI,IsolateOrigins,site-per-process",
                "--allow-running-insecure-content",
                "--ignore-certificate-errors",
                "--ignore-ssl-errors",
                "--ignore-certificate-errors-spki-list",
            ]);
        }

        // Privacy default: with no caller-supplied profile, run the whole browser
        // off-the-record so a login lives in memory only and never reaches disk.
        // This is the `--incognito` FLAG, not CDP's createBrowserContext: the MCP
        // adopts Chromium's initial tab, which stays in the default context, so a
        // CDP incognito context is created and then never used — verified, the
        // on-disk cookie store was byte-identical with and without it.
        // Setting user_data_dir is an explicit opt-in to persistence.

        if let Some(executable_path) = executable_path {
            config = config.chrome_executable(executable_path);
        }

        if !options.headless {
            config = config.with_head();
        }

        let (browser, handler) = Browser::launch(
            config
                .build()
                .map_err(|err| anyhow!("failed to build Chromium config: {err}"))?,
        )
        .await
        .context("failed to launch Chromium")?;

        Ok(Self::from_parts(
            browser,
            handler,
            scratch_user_data_dir,
            false,
        ))
    }

    /// Wires a connected browser to its background event pump. Shared by the
    /// launch and attach paths so both get identical health tracking.
    fn from_parts(
        browser: Browser,
        mut handler: Handler,
        scratch_user_data_dir: Option<(PathBuf, std::fs::File)>,
        attached: bool,
    ) -> Self {
        let healthy = Arc::new(AtomicBool::new(true));
        let handler_healthy = healthy.clone();
        let handler_task = tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                if let Err(err) = event {
                    if matches!(&err, chromiumoxide::error::CdpError::Serde(_)) {
                        continue;
                    }
                    tracing::warn!(%err, "chromiumoxide handler error");
                    if matches!(
                        err,
                        chromiumoxide::error::CdpError::Ws(_)
                            | chromiumoxide::error::CdpError::Io(_)
                    ) {
                        break;
                    }
                }
            }
            handler_healthy.store(false, Ordering::SeqCst);
            tracing::warn!("chromiumoxide handler ended; browser is unavailable");
        });

        Self {
            browser: Arc::new(Mutex::new(browser)),
            handler_task,
            healthy,
            scratch_user_data_dir,
            attached,
            focus_emulation: !attached,
            sensitive_nodes: SensitiveNodes::default(),
        }
    }

    fn wrap(&self, page: Page) -> BrowserPage {
        BrowserPage {
            page,
            sensitive_nodes: self.sensitive_nodes.clone(),
        }
    }

    /// Wraps a page we are about to drive, giving it page focus first when allowed.
    ///
    /// Measured: Chromium's initial tab reports `document.hasFocus() === false`, a
    /// tab from `new_page()` reports `true`, and Flutter Web drops the first
    /// `Input.insertText` into the unfocused one, which is the moment page focus
    /// flips. `Emulation.setFocusEmulationEnabled` makes the page focused before
    /// any typing without raising an OS window. Why Flutter drops the text was not
    /// traced into its engine.
    async fn driven(&self, page: Page) -> BrowserPage {
        if self.focus_emulation {
            if let Err(err) = page
                .execute(SetFocusEmulationEnabledParams::new(true))
                .await
            {
                tracing::warn!(%err, "focus emulation unavailable; typing into an unfocused page may be dropped");
            }
        }
        self.wrap(page)
    }

    /// Attaches to an already-running Chromium over its DevTools endpoint.
    ///
    /// The browser keeps whatever profile it was started with, so every login
    /// already in it is available — this is the escape hatch for "use my real
    /// Chrome". Accepts an `http://host:port` DevTools URL or a raw websocket
    /// URL. The browser is NOT ours: we never close it and never touch its
    /// profile directory.
    pub async fn attach(cdp_url: &str) -> Result<Self> {
        let websocket_url = devtools_websocket_url(cdp_url).await?;
        let (browser, handler) = Browser::connect(websocket_url.clone())
            .await
            .map_err(|_| anyhow!("failed to attach to Chromium DevTools WebSocket"))?;
        // Start the handler before fetching targets: chromiumoxide needs its
        // event loop running to receive the fetch response. Without this,
        // attaching to a browser with pre-existing tabs deadlocks here.
        let mut session = Self::from_parts(browser, handler, None, true);
        session
            .browser
            .lock()
            .await
            .fetch_targets()
            .await
            .map_err(|_| anyhow!("failed to discover existing Chromium targets"))?;
        // A failed version read leaves emulation off: the safe side for someone's browser.
        if let Ok(version) = session.browser.lock().await.version().await {
            session.focus_emulation = wants_focus_emulation(true, &version.user_agent);
        }
        Ok(session)
    }

    /// Returns cached transport health; a silent peer close needs `check_connection`.
    pub fn is_healthy(&self) -> bool {
        self.healthy.load(Ordering::SeqCst)
    }

    /// Checks whether the browser connection can be reused for the next command.
    pub async fn check_connection(&self) -> bool {
        if !self.is_healthy() {
            return false;
        }
        let connected = matches!(
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                self.browser.lock().await.version().await
            })
            .await,
            Ok(Ok(_))
        );
        if !connected {
            self.healthy.store(false, Ordering::SeqCst);
        }
        connected
    }

    /// Opens a new page.
    pub async fn new_page(&self) -> Result<BrowserPage> {
        let page = self
            .browser
            .lock()
            .await
            .new_page("about:blank")
            .await
            .context("failed to create Chromium page")?;

        Ok(self.driven(page).await)
    }

    /// Returns metadata for all open pages.
    /// Returns Chromium's first existing page, if any — so callers adopt the
    /// browser's initial tab instead of opening a redundant second one.
    pub async fn first_page(&self) -> Result<Option<BrowserPage>> {
        let mut pages = self
            .browser
            .lock()
            .await
            .pages()
            .await
            .context("failed to list Chromium pages")?;
        pages.sort_by_key(|page| page.target_id().inner().clone());
        let Some(page) = pages.into_iter().next() else {
            return Ok(None);
        };
        Ok(Some(self.driven(page).await))
    }

    /// Returns the browser's primary page, waiting briefly for Chromium's initial
    /// page to register before creating one — avoids a redundant second tab from a
    /// launch-time race where `pages()` is momentarily empty.
    pub async fn primary_page(&self) -> Result<BrowserPage> {
        for _ in 0..40 {
            if let Some(page) = self.first_page().await? {
                return Ok(page);
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        self.new_page().await
    }

    pub async fn tabs(&self, active_page: Option<&BrowserPage>) -> Result<Vec<TabInfo>> {
        let mut pages = self
            .browser
            .lock()
            .await
            .pages()
            .await
            .context("failed to list Chromium pages")?;
        pages.sort_by_key(|page| page.target_id().inner().clone());
        let active_target_id = active_page.map(BrowserPage::target_id);

        let mut tabs = Vec::with_capacity(pages.len());
        for page in pages {
            let browser_page = self.wrap(page);
            // A page that is mid-close/detached (or chrome:// mid-nav) can fail its
            // state read with "receiver is gone"; skip it rather than failing the
            // whole listing. (Review item 2.5 — brittle tab listing.)
            let Ok(state) = browser_page.state().await else {
                continue;
            };
            let target_id = browser_page.target_id();
            tabs.push(TabInfo {
                id: short_tab_id(&target_id),
                active: active_target_id.as_ref() == Some(&target_id),
                target_id,
                url: state.url,
                title: state.title,
            });
        }

        Ok(tabs)
    }

    /// Activates and returns a page selected by short id, full target id, or index.
    pub async fn switch_tab(&self, tab_ref: &str) -> Result<BrowserPage> {
        let page = self.driven(self.resolve_tab(tab_ref).await?).await;
        page.page
            .activate()
            .await
            .with_context(|| format!("failed to activate tab {tab_ref}"))?;
        Ok(page)
    }

    /// Closes a page selected by short id, full target id, or index.
    /// Closes the tab and returns its full target id (so the caller can tell
    /// whether the active tab was the one closed).
    pub async fn close_tab(&self, tab_ref: &str) -> Result<String> {
        let page = self.resolve_tab(tab_ref).await?;
        let target_id = page.target_id().as_ref().to_string();
        page.close()
            .await
            .with_context(|| format!("failed to close tab {tab_ref}"))?;
        Ok(target_id)
    }

    /// Closes the Chromium browser.
    ///
    /// A no-op when attached: that browser belongs to the user, and closing it
    /// would take their windows (and their logged-in session) down with it.
    pub async fn close(&self) -> Result<()> {
        if self.attached {
            tracing::debug!("attached browser left running; close is a no-op");
            return Ok(());
        }
        let mut browser = self.browser.lock().await;
        // Chromium can acknowledge Browser.close without exiting (or stop
        // answering CDP entirely). Bound both graceful stages, then kill and
        // reap the process we own so shutdown cannot wedge the actor forever.
        let shutdown_timeout = std::time::Duration::from_secs(5);
        let _ = tokio::time::timeout(shutdown_timeout, browser.close()).await;
        match tokio::time::timeout(shutdown_timeout, browser.wait()).await {
            Ok(Ok(_)) => Ok(()),
            _ => match tokio::time::timeout(shutdown_timeout, browser.kill()).await {
                Ok(Some(result)) => result.context("failed to kill and reap Chromium browser"),
                Ok(None) => Ok(()),
                Err(_) => Err(anyhow!(
                    "timed out reaping Chromium after forced termination"
                )),
            },
        }
    }

    async fn resolve_tab(&self, tab_ref: &str) -> Result<Page> {
        let mut pages = self
            .browser
            .lock()
            .await
            .pages()
            .await
            .context("failed to list Chromium pages")?;
        pages.sort_by_key(|page| page.target_id().inner().clone());
        page_by_ref(pages, tab_ref).with_context(|| format!("tab {tab_ref} not found"))
    }
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        self.handler_task.abort();
        // Only a throwaway profile is ours to delete; a caller-supplied one holds
        // their cookies, and an attached browser's profile is never ours at all.
        // Best effort: Chromium may still hold the profile here, since it is only
        // reaped in the background. Whatever survives is swept by the next
        // session's startup GC, which is what actually bounds the leak.
        if let Some((dir, _lock)) = &self.scratch_user_data_dir {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Thin wrapper around a Chromium page.
#[derive(Debug, Clone)]
pub struct BrowserPage {
    page: Page,
    sensitive_nodes: SensitiveNodes,
}

impl BrowserPage {
    /// Navigates this page to `url`.
    ///
    /// Returns `Ok(None)` when the page reached `load` within the readiness
    /// budget, or `Ok(Some(status))` when it did not. A readiness timeout is NOT
    /// a navigation failure: the document is committed and the DOM is usable, the
    /// page just never finished fetching every subresource — the everyday case of
    /// a hanging analytics beacon or a long-poll. Treating that as an error made
    /// `browser_navigate` fail after 30s on a page the agent could have worked
    /// with. Only a real failure (bad host, blocked scheme) is still `Err`.
    ///
    /// Mirrors upstream's `_navigate_and_wait` -> `NavigationCompleteEvent.loading_status`.
    pub async fn navigate(&self, url: &str) -> Result<Option<String>> {
        // Upstream waits 3s same-domain / 8s cross-domain; one flat budget is enough.
        const READINESS_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);

        // A new document has new nodes; ids from another renderer can collide.
        self.sensitive_nodes_guard()
            .remove(self.page.target_id().inner());

        match tokio::time::timeout(READINESS_BUDGET, self.page.goto(url)).await {
            Ok(result) => {
                result.with_context(|| format!("failed to navigate to {url}"))?;
                Ok(None)
            }
            Err(_) => {
                // chromiumoxide resolves `goto` only on the `load` lifecycle event
                // and keeps the watcher armed until its own 30s deadline, queueing
                // any later navigation behind it. stopLoading makes Chrome emit
                // frameStoppedLoading, which retires the watcher now. Best effort:
                // if it does not land we still report the partial load.
                let _ = self.page.execute(StopLoadingParams::default()).await;
                Ok(Some(format!(
                    "page did not finish loading within {}s; the DOM is committed and usable but some subresources are still pending",
                    READINESS_BUDGET.as_secs()
                )))
            }
        }
    }

    fn sensitive_nodes_guard(&self) -> std::sync::MutexGuard<'_, HashMap<String, HashSet<i64>>> {
        // A poisoned set is still a valid set; never skip redaction over it.
        self.sensitive_nodes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Evaluates `expression` in the main frame's *current* execution context.
    ///
    /// `Page::evaluate` pins the context id chromiumoxide cached, and that context
    /// is already destroyed while a navigation commits ("Cannot find context with
    /// specified id"). A raw `Runtime.evaluate` without a `contextId` lets Chrome
    /// pick the live one. Promises are awaited and results returned by value, as
    /// `Page::evaluate` does; an uncaught exception is an error.
    async fn eval(&self, expression: impl Into<String>) -> Result<EvaluationResult> {
        let params = EvaluateParams::builder()
            .expression(expression)
            .await_promise(true)
            .return_by_value(true)
            .build()
            .map_err(|e| anyhow!("invalid script: {e}"))?;
        let returns = self.page.execute(params).await?.result;
        if let Some(exception) = returns.exception_details {
            let detail = exception
                .exception
                .and_then(|object| object.description)
                .unwrap_or(exception.text);
            bail!("JavaScript exception: {detail}");
        }
        Ok(EvaluationResult::new(returns.result))
    }

    /// Returns current URL and title.
    pub async fn state(&self) -> Result<PageState> {
        let url = self
            .page
            .url()
            .await
            .context("failed to read page URL")?
            .unwrap_or_default();
        let title = self
            .eval("document.title")
            .await
            .context("failed to read page title")?
            .into_value()
            .context("failed to decode page title")?;

        Ok(PageState { url, title })
    }

    /// Returns the current page HTML.
    pub async fn content(&self) -> Result<String> {
        // Same script as `Page::content`, which is pinned to a cached context.
        self.eval(
            "(() => { let html = ''; \
             if (document.doctype) html = new XMLSerializer().serializeToString(document.doctype); \
             if (document.documentElement) html += document.documentElement.outerHTML; \
             return html; })()",
        )
        .await
        .context("failed to read page content")?
        .into_value()
        .context("failed to decode page content")
    }

    /// Returns full page HTML, or one selected element's outer HTML.
    pub async fn html(&self, selector: Option<&str>) -> Result<String> {
        if let Some(selector) = selector {
            return self
                .page
                .find_element(selector)
                .await
                .with_context(|| format!("no element found for selector: {selector}"))?
                .outer_html()
                .await
                .context("failed to read element outer HTML")?
                .with_context(|| format!("no element found for selector: {selector}"));
        }

        self.content().await
    }

    /// Captures a screenshot in the requested [`ScreenshotFormat`].
    pub async fn screenshot_image(
        &self,
        full_page: bool,
        format: ScreenshotFormat,
    ) -> Result<Vec<u8>> {
        let mut params = ScreenshotParams::builder().full_page(full_page);
        params = match format {
            // Quality only applies to lossy formats; Chromium rejects it on PNG.
            ScreenshotFormat::Jpeg => params.format(CaptureScreenshotFormat::Jpeg).quality(85),
            ScreenshotFormat::Png => params.format(CaptureScreenshotFormat::Png),
        };
        self.page
            .screenshot(params.build())
            .await
            .context("failed to capture page screenshot")
    }

    /// Overrides the page's device metrics (CSS viewport).
    ///
    /// Responsive behaviour can only be checked at a real width, and the MCP had
    /// no way to set one — every screenshot came back at the launch size. This
    /// applies `Emulation.setDeviceMetricsOverride` to the ACTIVE page, so the
    /// browser (and therefore the session and its cookies) is preserved; a caller
    /// can resize, capture, and resize back without logging in again.
    ///
    /// `width`/`height` of 0 clears the override and restores the window size.
    ///
    /// Clearing goes through `Emulation.clearDeviceMetricsOverride`, NOT a 0x0
    /// `setDeviceMetricsOverride`: despite the protocol docs saying 0 disables a
    /// dimension, a 0x0 set leaves the previous override in force (verified — the
    /// page stayed at the emulated width), and leaves `mobile` applied too.
    pub async fn set_viewport(&self, width: u32, height: u32, mobile: bool) -> Result<()> {
        if width == 0 && height == 0 {
            self.page
                .execute(ClearDeviceMetricsOverrideParams::default())
                .await
                .context("failed to clear device metrics override")?;
            return Ok(());
        }

        let params = SetDeviceMetricsOverrideParams::builder()
            .mobile(mobile)
            .width(width as i64)
            .height(height as i64)
            .device_scale_factor(1.0)
            .build()
            .map_err(|error| anyhow!("invalid device metrics: {error}"))?;
        self.page
            .execute(params)
            .await
            .context("failed to set device metrics override")?;
        Ok(())
    }

    /// Scrolls the page by one standard MCP increment.
    ///
    /// A window that scrolls at all gets `scrollBy`, which is a no-op at either
    /// end. A window that cannot scroll (Flutter Web draws its own scrollables in
    /// a fixed window; an open modal sets `overflow: hidden`; some pages scroll
    /// inside a container) gets a wheel event at the viewport centre, which scrolls
    /// whatever sits under the pointer.
    pub async fn scroll(&self, direction: &str) -> Result<()> {
        let amount = match direction {
            "up" => -500,
            "down" => 500,
            other => return Err(anyhow!("unsupported scroll direction: {other}")),
        };
        // `window.` throughout: a page's top-level `let scrollY` would shadow a bare
        // global in this page-scope script. The viewport takes its overflow from
        // <html>, or from <body> when <html> leaves it visible.
        let script = format!(
            "(() => {{ const html = document.documentElement; \
             const lock = s => s === 'hidden' || s === 'clip'; \
             const root = getComputedStyle(html).overflowY; \
             const locked = lock(root) || (root === 'visible' && document.body \
                 && lock(getComputedStyle(document.body).overflowY)); \
             const d = document.scrollingElement || html; \
             const can = !locked && d.scrollHeight - window.innerHeight > 1; \
             if (can) window.scrollBy(0, {amount}); \
             return [can, window.innerWidth / 2, window.innerHeight / 2]; }})()"
        );
        let (window_moved, x, y): (bool, f64, f64) = self
            .eval(script)
            .await
            .context("failed to scroll page")?
            .into_value()
            .context("failed to decode scroll result")?;
        if window_moved {
            return Ok(());
        }
        self.page
            .execute(
                DispatchMouseEventParams::builder()
                    .r#type(DispatchMouseEventType::MouseWheel)
                    .x(x)
                    .y(y)
                    .delta_x(0.0)
                    .delta_y(f64::from(amount))
                    .build()
                    .map_err(|error| anyhow!("failed to build wheel event: {error}"))?,
            )
            .await
            .context("failed to dispatch wheel event")?;
        Ok(())
    }

    /// Returns the current vertical scroll offset.
    pub async fn scroll_y(&self) -> Result<f64> {
        self.eval("window.scrollY")
            .await
            .context("failed to read scroll position")?
            .into_value()
            .context("failed to decode scroll position")
    }

    /// Returns the current horizontal scroll offset.
    pub async fn scroll_x(&self) -> Result<f64> {
        self.eval("window.scrollX")
            .await
            .context("failed to read scroll position")?
            .into_value()
            .context("failed to decode scroll position")
    }

    /// Navigates back in browser history.
    pub async fn go_back(&self) -> Result<()> {
        self.eval("window.history.back()")
            .await
            .context("failed to navigate back")?;
        // Back navigation may not fire a lifecycle event (SPA hash routes, data:
        // URLs, no history entry); wait briefly but never hang or hard-fail if it
        // doesn't. (Review item 1.6 — robust go_back.)
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.page.wait_for_navigation(),
        )
        .await;
        Ok(())
    }

    /// Returns this page's full Chromium target id.
    pub fn target_id(&self) -> String {
        self.page.target_id().as_ref().to_string()
    }

    /// Returns whether the current DOM has at least one match for `selector`.
    pub async fn query_selector_exists(&self, selector: &str) -> Result<bool> {
        let script = format!(
            "document.querySelector({selector}) !== null",
            selector = serde_json::to_string(selector)?
        );

        self.eval(script)
            .await
            .context("failed to query DOM selector")?
            .into_value()
            .context("failed to decode selector query result")
    }

    /// Evaluates JavaScript in the current page and decodes the result as JSON.
    #[cfg(feature = "live-chrome")]
    pub async fn evaluate_json(&self, script: &str) -> Result<serde_json::Value> {
        let result = self
            .eval(script)
            .await
            .with_context(|| format!("failed to evaluate script: {script}"))?;
        // A void/undefined result (e.g. calling a function that returns nothing)
        // has no remote value; treat it as JSON null rather than an error.
        Ok(result.into_value().unwrap_or(serde_json::Value::Null))
    }

    /// Reads the browser clipboard as text.
    ///
    /// This is Chromium's clipboard, which is what a page's "Copy" button writes
    /// to — the point being to capture text a site hands you without a human
    /// pressing Cmd-V. Headless Chromium keeps this clipboard in-process, so it
    /// is NOT the OS clipboard; reading what you copied in another app needs a
    /// system tool (`pbpaste`), not this.
    pub async fn read_clipboard(&self) -> Result<String> {
        // Without the grant, readText() rejects with NotAllowedError.
        self.grant_clipboard_permission().await?;

        // readText() returns a Promise, so this resolves it in-page and reports a
        // rejection as a value rather than letting it surface as an eval error.
        let evaluated = self
            .eval(
                r#"
                (async () => {
                    try {
                        return { ok: true, text: await navigator.clipboard.readText() };
                    } catch (error) {
                        return { ok: false, error: String(error) };
                    }
                })()
                "#,
            )
            .await;
        self.reset_clipboard_permission().await;
        let value: serde_json::Value = evaluated
            .context("failed to read the clipboard")?
            .into_value()
            .context("failed to decode the clipboard result")?;

        if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
            return Ok(value
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned());
        }
        Err(anyhow!(
            "clipboard read was refused: {}",
            value
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown error")
        ))
    }

    /// Builds a selector map from fused DOM, DOMSnapshot, and AX trees.
    pub async fn selector_map(&self) -> Result<Vec<SelectorMapElement>> {
        let dom_tree = self
            .page
            .execute(GetDocumentParams::builder().depth(-1).pierce(true).build())
            .await
            .context("failed to read flattened DOM")?
            .result
            .root;
        let snapshot = self
            .page
            .execute(
                CaptureSnapshotParams::builder()
                    .computed_styles(REQUIRED_COMPUTED_STYLES.iter().copied())
                    .include_paint_order(true)
                    .include_dom_rects(true)
                    .build()
                    .map_err(|error| anyhow!("failed to build DOM snapshot request: {error}"))?,
            )
            .await
            .context("failed to capture DOM snapshot")?;
        // The Accessibility domain must be enabled before getFullAXTree, and some
        // targets don't support it — enable best-effort and degrade gracefully:
        // AX roles refine detection, but JS listeners + tags/attrs still classify
        // elements, so a missing AX tree must not fail get_state.
        let _ = self
            .page
            .execute(chromiumoxide::cdp::browser_protocol::accessibility::EnableParams::default())
            .await;
        let ax_nodes = self
            .page
            .execute(GetFullAxTreeParams::builder().build())
            .await
            .map(|tree| tree.nodes.clone())
            .unwrap_or_else(|err| {
                tracing::warn!(%err, "accessibility tree unavailable; continuing without AX roles");
                Vec::new()
            });
        let scroll_x = self.scroll_x().await.unwrap_or(0.0);
        let scroll_y = self.scroll_y().await.unwrap_or(0.0);
        let mut enhanced_nodes = HashMap::new();
        collect_enhanced_dom_nodes(&dom_tree, &mut enhanced_nodes);
        merge_snapshot(
            &snapshot,
            scroll_x,
            scroll_y,
            &mut enhanced_nodes,
            self.sensitive_nodes_guard()
                .entry(self.page.target_id().inner().clone())
                .or_default(),
        );
        merge_ax_tree(&ax_nodes, &mut enhanced_nodes);
        // The JS click-listener probe does per-node CDP round-trips, so on very
        // large pages it would stall get_state for tens of seconds. Skip it past
        // a threshold (Python similarly bails on huge DOMs); AX roles, interactive
        // tags, onclick, and tabindex still classify elements.
        let listener_probe_ids = visible_backend_node_ids(&enhanced_nodes);
        if listener_probe_ids.len() <= MAX_LISTENER_PROBE_NODES {
            let js_click_listener_backend_ids = self
                .js_click_listener_backend_ids(&listener_probe_ids)
                .await;
            for backend_node_id in js_click_listener_backend_ids {
                if let Some(node) = enhanced_nodes.get_mut(&backend_node_id) {
                    node.has_js_click_listener = true;
                }
            }
        } else {
            tracing::warn!(
                visible_nodes = listener_probe_ids.len(),
                threshold = MAX_LISTENER_PROBE_NODES,
                "skipping JS click-listener detection on a very large page; relying on AX/tag/attribute heuristics"
            );
        }

        let mut candidates = Vec::new();
        collect_interactive_elements(&dom_tree, &enhanced_nodes, &mut candidates);
        apply_paint_order_occlusion_filter(&mut candidates, &enhanced_nodes);
        apply_bounding_box_containment_filter(&dom_tree, &enhanced_nodes, &mut candidates);

        // A `<select>`'s candidate text comes from `descendant_text`, which
        // concatenates EVERY option label ("Choose a city node ... Shanghai
        // (dev) ..."). That is useless to the model — it can't tell which
        // option is selected and the string grows without bound. Replace it
        // with the selected option's label (or a placeholder + option count)
        // via one batched evaluate over the select candidates only.
        self.enrich_select_text(&mut candidates).await;

        let elements = candidates
            .into_iter()
            .enumerate()
            .map(|(index, candidate)| candidate.into_element(index))
            .collect();

        Ok(elements)
    }

    /// Replaces each `<select>` candidate's concatenated option-label text with
    /// the currently selected option's label (or a placeholder noting how many
    /// options exist when none is chosen). One `page.evaluate` call regardless
    /// of select count; non-select candidates are untouched.
    ///
    /// The CDP DOM `Node` carries HTML attributes but not live DOM properties
    /// like `HTMLSelectElement.value` or `selectedIndex`, so the selected option
    /// cannot be read from the snapshot — only from a live JS read. Backend node
    /// ids are not visible to page JS, so selects are matched positionally: the
    /// page reports every `<select>` in DOM order, and if that count matches the
    /// candidate select count, they are paired in order. A mismatch (one select
    /// was filtered as hidden/occluded) skips enrichment entirely rather than
    /// risk mis-assignment. Errors are tolerated — a failed read leaves the
    /// original concatenated text in place, which is inaccurate but still lets
    /// the model address the element by index.
    async fn enrich_select_text(&self, candidates: &mut [SelectorMapCandidate]) {
        let select_count = candidates.iter().filter(|c| c.tag() == "select").count();
        if select_count == 0 {
            return;
        }

        let read_script = r#"
            (() => {
                const selects = Array.from(document.querySelectorAll("select"));
                return selects.map(s => {
                    const idx = s.selectedIndex;
                    const count = s.options.length;
                    if (idx >= 0 && s.options[idx]) {
                        return { label: s.options[idx].text.trim(), count };
                    }
                    // Nothing selected: report the first option (often the
                    // placeholder) plus the option count so the model knows the
                    // dropdown is unset and how many choices it has.
                    const first = count > 0 ? s.options[0].text.trim() : "";
                    return { label: first, count, unset: true };
                });
            })()
        "#;
        let result = match self.eval(read_script).await {
            Ok(evaluation) => match evaluation.into_value::<serde_json::Value>() {
                Ok(value) => value,
                Err(err) => {
                    tracing::warn!(%err, "select text enrichment failed; keeping concatenated option labels");
                    return;
                }
            },
            Err(err) => {
                tracing::warn!(%err, "select text enrichment failed; keeping concatenated option labels");
                return;
            }
        };
        let Some(select_infos) = result.as_array() else {
            return;
        };
        if select_infos.len() != select_count {
            // The DOM has a different number of selects than the candidate list
            // (one may have been filtered as hidden/occluded). Positional
            // assignment would be wrong, so leave the original text alone.
            tracing::debug!(
                candidate_selects = select_count,
                dom_selects = select_infos.len(),
                "select count mismatch; skipping text enrichment"
            );
            return;
        }
        let mut info_iter = select_infos.iter();
        for candidate in candidates.iter_mut() {
            if candidate.tag() != "select" {
                continue;
            }
            let Some(info) = info_iter.next() else {
                break;
            };
            let label = info
                .get("label")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let count = info
                .get("count")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let unset = info
                .get("unset")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let text = if unset {
                format!("{label} ({count} options)")
            } else {
                label.to_owned()
            };
            if !text.trim().is_empty() {
                candidate.set_text(text);
            }
        }
    }

    async fn js_click_listener_backend_ids(
        &self,
        backend_node_ids: &[BackendNodeId],
    ) -> HashSet<i64> {
        let mut ids = HashSet::new();

        for &backend_node_id in backend_node_ids {
            let Ok(resolved) = self
                .page
                .execute(
                    ResolveNodeParams::builder()
                        .backend_node_id(backend_node_id)
                        .object_group("browser-use-selector-map")
                        .build(),
                )
                .await
            else {
                continue;
            };

            let Some(object_id) = resolved.object.object_id.clone() else {
                continue;
            };

            let listeners = self
                .page
                .execute(
                    GetEventListenersParams::builder()
                        .object_id(object_id.clone())
                        .build()
                        .expect("event listener params are valid"),
                )
                .await;
            let _ = self.page.execute(ReleaseObjectParams::new(object_id)).await;

            let Ok(listeners) = listeners else {
                continue;
            };

            let mut has_click_listener = false;
            for listener in &listeners.listeners {
                if is_click_like_event(&listener.r#type) {
                    has_click_listener = true;
                    if let Some(listener_backend_node_id) = listener.backend_node_id {
                        ids.insert(*listener_backend_node_id.inner());
                    }
                }
            }

            if has_click_listener {
                ids.insert(*backend_node_id.inner());
            }
        }

        ids
    }

    fn element_for_backend_node_id_from_map(
        elements: Vec<SelectorMapElement>,
        backend_node_id: i64,
    ) -> Result<SelectorMapElement> {
        elements
            .into_iter()
            .find(|element| element.backend_node_id_value() == backend_node_id)
            .with_context(|| format!("backend node id {backend_node_id} not found or not visible"))
    }

    async fn current_element_by_backend_node_id(
        &self,
        backend_node_id: i64,
    ) -> Result<SelectorMapElement> {
        Self::element_for_backend_node_id_from_map(self.selector_map().await?, backend_node_id)
    }

    /// Clicks an element from the current selector map by index.
    pub async fn click_element(&self, index: usize) -> Result<()> {
        let element = self
            .selector_map()
            .await?
            .into_iter()
            .find(|element| element.index == index)
            .with_context(|| format!("interactive element index {index} not found"))?;

        self.click_backend_node_id(element.backend_node_id_value())
            .await
            .with_context(|| format!("failed to click interactive element index {index}"))?;
        Ok(())
    }

    /// Bounding box in TOP-LEVEL viewport coordinates.
    ///
    /// DOMSnapshot bounds are frame-LOCAL: an element inside an iframe reports
    /// coordinates relative to that iframe's own document, with no offset for
    /// where the iframe sits in the page. Dispatching a synthetic mouse event at
    /// those coordinates therefore clicks whatever happens to occupy that spot in
    /// the MAIN document — verified: an iframe button "click" fired the
    /// top-document button instead, silently.
    ///
    /// `DOM.getContentQuads` returns quads "relative to viewport" with every frame
    /// offset, scroll, and transform already applied by Chromium, so it is the
    /// authority for where to click. Returns None when the node has no rendered
    /// box (display:none, detached).
    async fn viewport_click_rect(&self, backend_node_id: i64) -> Option<Rect> {
        // Force a synchronous reflow first. Verified: straight after a DOM mutation
        // getContentQuads returns the element's PRE-mutation box (a reordered
        // button reported its old slot, so the click landed on whatever had moved
        // into that slot), and a DOM.getDocument refresh does NOT fix it -- the
        // stale part is layout, not the node tree. Reading offsetHeight flushes it.
        let _ = self.eval("document.documentElement.offsetHeight").await;
        let quads = self
            .page
            .execute(
                GetContentQuadsParams::builder()
                    .backend_node_id(BackendNodeId::new(backend_node_id))
                    .build(),
            )
            .await
            .ok()?;
        // A quad is [x1,y1, x2,y2, x3,y3, x4,y4]; inline nodes yield several and
        // the first is the leading box, which is what a user would click.
        Rect::from_quad_points(quads.result.quads.first()?.inner())
    }

    /// CSS-pixel `(width, height)` of the viewport, or infinite when it cannot be
    /// read, which leaves only the negative-coordinate test in force.
    async fn viewport_size(&self) -> (f64, f64) {
        self.eval("[window.innerWidth, window.innerHeight]")
            .await
            .ok()
            .and_then(|result| result.into_value::<[f64; 2]>().ok())
            .map_or((f64::INFINITY, f64::INFINITY), |[w, h]| (w, h))
    }

    /// Clicks an element by stable Chromium backend node id.
    ///
    /// A node whose box centre is inside the viewport gets a compositor mouse event
    /// there (a trusted event with pointerdown, which canvas/Flutter overlays and
    /// pointer-driven widgets need). Tiny nodes and nodes whose centre is off screen
    /// — Flutter Web's 1×1 `flt-semantics-placeholder` at (-1, -1) — are activated
    /// with `HTMLElement.click()`, because a mouse event at that centre misses.
    pub async fn click_backend_node_id(&self, backend_node_id: i64) -> Result<()> {
        match self.viewport_click_rect(backend_node_id).await {
            Some(bounds) if !bounds.prefers_dom_click(self.viewport_size().await) => {
                let (x, y) = bounds.center();
                self.click_coordinates(x, y).await
            }
            Some(_) => self.dom_click_backend_node_id(backend_node_id).await,
            // No box means hidden or detached. Refuse unless the node is still an
            // interactive element, rather than click something the user cannot see.
            None => {
                self.current_element_by_backend_node_id(backend_node_id)
                    .await?;
                self.dom_click_backend_node_id(backend_node_id).await
            }
        }
    }

    /// Activates a node via the DOM `click()` method (and `focus()` first).
    async fn dom_click_backend_node_id(&self, backend_node_id: i64) -> Result<()> {
        let resolved = self
            .page
            .execute(
                ResolveNodeParams::builder()
                    .backend_node_id(BackendNodeId::new(backend_node_id))
                    .object_group("browser-use-dom-click")
                    .build(),
            )
            .await
            .with_context(|| {
                format!("failed to resolve backend node {backend_node_id} for DOM click")
            })?;
        let object_id = resolved.object.object_id.clone().ok_or_else(|| {
            anyhow!("backend node {backend_node_id} has no remote object for DOM click")
        })?;

        let call = CallFunctionOnParams::builder()
            .function_declaration(
                // SVG and MathML elements have no click(); dispatch the event instead.
                "function() { \
                    if (typeof this.focus === 'function') { this.focus(); } \
                    if (typeof this.click === 'function') { this.click(); } \
                    else { this.dispatchEvent(new MouseEvent('click', \
                        {bubbles: true, cancelable: true, view: window})); } \
                }",
            )
            .object_id(object_id.clone())
            .user_gesture(true)
            .return_by_value(true)
            .build()
            .map_err(|error| anyhow!("failed to build DOM click: {error}"))?;
        let outcome = self.page.execute(call).await;
        let _ = self.page.execute(ReleaseObjectParams::new(object_id)).await;
        let outcome = outcome
            .with_context(|| format!("DOM click failed on backend node {backend_node_id}"))?;
        if let Some(details) = &outcome.exception_details {
            // `text` is the bare "Uncaught"; the thrown error's own description
            // is the part that says what went wrong.
            let reason = details
                .exception
                .as_ref()
                .and_then(|exception| exception.description.as_deref())
                .unwrap_or(&details.text);
            return Err(anyhow!(
                "DOM click threw on backend node {backend_node_id}: {reason}"
            ));
        }
        tokio::time::sleep(POST_CLICK_SETTLE_DELAY).await;
        Ok(())
    }

    /// Dispatches a synthetic mouse click at viewport coordinates.
    pub async fn click_coordinates(&self, x: f64, y: f64) -> Result<()> {
        self.dispatch_mouse_event(DispatchMouseEventType::MousePressed, x, y)
            .await?;
        self.dispatch_mouse_event(DispatchMouseEventType::MouseReleased, x, y)
            .await?;
        tokio::time::sleep(POST_CLICK_SETTLE_DELAY).await;
        Ok(())
    }

    /// Focuses an indexed element and types text into it.
    pub async fn type_into_element(&self, index: usize, text: &str) -> Result<()> {
        let element = self
            .selector_map()
            .await?
            .into_iter()
            .find(|element| element.index == index)
            .with_context(|| format!("interactive element index {index} not found"))?;

        self.type_into_backend_node_id(element.backend_node_id_value(), text)
            .await
            .with_context(|| format!("failed to type into interactive element index {index}"))?;

        Ok(())
    }

    /// Focuses an element by stable Chromium backend node id and types text into it.
    pub async fn type_into_backend_node_id(&self, backend_node_id: i64, text: &str) -> Result<()> {
        if self
            .fill_native_backend_node_id(backend_node_id, text)
            .await?
        {
            return Ok(());
        }
        self.insert_text_into_focused_element(text).await
    }

    /// Clicks viewport coordinates, optionally clears the focused field, then types text.
    ///
    /// For Flutter/canvas apps that expose no DOM inputs, coordinate click often
    /// focuses a hidden text field; `InsertText` then reaches the active element.
    pub async fn type_at_coordinates(&self, x: f64, y: f64, text: &str, clear: bool) -> Result<()> {
        self.click_coordinates(x, y).await?;
        if clear {
            self.clear_focused_element_by_keyboard().await?;
        }
        if text.is_empty() {
            return Ok(());
        }
        self.insert_text_into_focused_element(text).await
    }

    /// Writes text to the browser clipboard (Chromium in-process clipboard).
    ///
    /// `navigator.clipboard` only exists in a secure context, so this cannot work
    /// on a plain `http://` or `data:` page. The check below reports that as such
    /// rather than letting it surface as "Cannot read properties of undefined".
    pub async fn write_clipboard(&self, text: &str) -> Result<()> {
        self.grant_clipboard_permission().await?;
        let encoded = serde_json::to_string(text).context("failed to encode clipboard text")?;
        let evaluated = self
            .eval(format!(
                r#"
                (async () => {{
                    if (!navigator.clipboard) {{
                        return {{ ok: false, insecure: true }};
                    }}
                    try {{
                        await navigator.clipboard.writeText({encoded});
                        return {{ ok: true }};
                    }} catch (error) {{
                        return {{ ok: false, error: String(error) }};
                    }}
                }})()
                "#
            ))
            .await;
        self.reset_clipboard_permission().await;
        let value: serde_json::Value = evaluated
            .context("failed to write the clipboard")?
            .into_value()
            .context("failed to decode clipboard write result")?;

        if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
            return Ok(());
        }
        if value.get("insecure").and_then(serde_json::Value::as_bool) == Some(true) {
            return Err(anyhow!(
                "the clipboard API is unavailable on this page: it needs a secure context \
                 (https, or http on localhost). Use browser_type with coordinates instead."
            ));
        }
        let message = value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown clipboard write error");
        Err(anyhow!("clipboard write failed: {message}"))
    }

    /// Clicks coordinates, optionally clears the field, then pastes text.
    ///
    /// Paste is often more reliable than `InsertText` for Flutter web inputs.
    ///
    /// The clipboard is staged *before* the field is cleared: where it is
    /// unavailable (an insecure context) the call fails with the field exactly as
    /// the caller left it, instead of wiped. Afterwards the clipboard gets its
    /// previous text back, or is emptied when that cannot be read, so pasted text
    /// (a password, say) is not left on it.
    pub async fn paste_at_coordinates(
        &self,
        x: f64,
        y: f64,
        text: &str,
        clear: bool,
    ) -> Result<()> {
        self.click_coordinates(x, y).await?;
        let previous = self.read_clipboard().await.ok();
        self.write_clipboard(text).await?;
        let pasted = async {
            if clear {
                self.clear_focused_element_by_keyboard().await?;
            }
            self.run_editing_command("paste", "v").await
        }
        .await;
        let _ = self
            .write_clipboard(previous.as_deref().unwrap_or_default())
            .await;
        pasted
    }

    /// Dispatches a key or key combo (e.g. `Enter`, `Tab`, `Meta+a`, `Control+v`).
    ///
    /// What each event carries (editing commands, text) is decided in [`keys`].
    pub async fn press_key(&self, key: &str) -> Result<()> {
        for (phase, event) in plan_key_press(key)? {
            self.dispatch_key_event(phase, &event).await?;
        }
        Ok(())
    }

    /// Runs a Chromium editing command (`selectAll`, `paste`, …) on the focused element.
    ///
    /// A synthetic accelerator dispatched over CDP does **not** run the shortcut
    /// on its own: Chromium resolves editing shortcuts in the browser process
    /// from a real OS key event, so `Input.dispatchKeyEvent` alone leaves the
    /// selection untouched (a bare Meta+A is a silent no-op, which made a
    /// "replace" corrupt the field instead). The `commands` field is CDP's
    /// supported way to request the command explicitly, and it also removes any
    /// dependence on which OS the browser is running.
    async fn run_editing_command(&self, command: &'static str, key: &str) -> Result<()> {
        for (phase, event) in editing_command_events(command, key) {
            self.dispatch_key_event(phase, &event).await?;
        }
        Ok(())
    }

    /// Clears the focused field through the keyboard.
    ///
    /// Canvas and Flutter fields have no DOM node to reset, so the native-setter
    /// path used by `clear_backend_node_id` is unavailable here.
    async fn clear_focused_element_by_keyboard(&self) -> Result<()> {
        self.run_editing_command("selectAll", "a").await?;
        self.press_key("Backspace").await
    }

    /// The current page's origin when it has a real one, for scoping a permission
    /// grant to it. `data:` and `about:` pages have an opaque origin and no secure
    /// context, so there is nothing to grant and the clipboard check reports why.
    async fn page_origin(&self) -> Option<String> {
        let url = self.page.url().await.ok().flatten()?;
        let parsed = url::Url::parse(&url).ok()?;
        matches!(parsed.scheme(), "http" | "https").then(|| parsed.origin().ascii_serialization())
    }

    /// Grants clipboard access to the current origin and focuses the tab.
    ///
    /// `writeText` is gated on `clipboardSanitizedWrite` (not the read permission)
    /// and additionally refuses to run in an unfocused document, which a
    /// background automation tab always is until brought to the front. Every
    /// caller pairs this with [`Self::reset_clipboard_permission`], so no origin
    /// keeps clipboard access after the tool call that needed it.
    async fn grant_clipboard_permission(&self) -> Result<()> {
        let Some(origin) = self.page_origin().await else {
            return Ok(());
        };
        self.page
            .execute(
                GrantPermissionsParams::builder()
                    .origin(origin)
                    .permission(PermissionType::ClipboardReadWrite)
                    .permission(PermissionType::ClipboardSanitizedWrite)
                    .build()
                    .map_err(|error| anyhow!("invalid clipboard permission request: {error}"))?,
            )
            .await
            .context("failed to grant clipboard permission")?;
        self.page
            .execute(BringToFrontParams::default())
            .await
            .context("failed to focus the tab for clipboard access")?;
        Ok(())
    }

    /// Drops the permission overrides set by [`Self::grant_clipboard_permission`].
    /// Best effort: a failed reset must not turn a finished paste into an error.
    async fn reset_clipboard_permission(&self) {
        let _ = self.page.execute(ResetPermissionsParams::default()).await;
    }

    /// Inserts text into whatever currently has focus, then nudges the framework.
    ///
    /// CDP's InsertText and key events fire native input events in most cases,
    /// but modern frameworks (Vue 3 v-model, React controlled inputs) sometimes
    /// miss the final value because the native event races with the framework's
    /// reactivity tick. A JS-level re-dispatch of the native input event
    /// (bubbles:true) is a no-op when the framework already saw the change, and
    /// a fix when it didn't. This mirrors what `clear_backend_node_id` does.
    async fn insert_text_into_focused_element(&self, text: &str) -> Result<()> {
        if let Err(insert_error) = self.page.execute(InsertTextParams::new(text)).await {
            self.dispatch_text_as_key_events(text)
                .await
                .with_context(|| {
                    format!("failed to type text after insertText failed: {insert_error}")
                })?;
        }

        self.eval(
            r#"
                (() => {
                    const el = document.activeElement;
                    if (!el) return false;
                    el.dispatchEvent(new Event('input', { bubbles: true }));
                    el.dispatchEvent(new Event('change', { bubbles: true }));
                    return true;
                })()
                "#,
        )
        .await
        .context("failed to dispatch framework input events after typing")?;
        Ok(())
    }

    async fn dispatch_key_event(&self, phase: KeyPhase, event: &KeyEvent) -> Result<()> {
        let event_type = match phase {
            KeyPhase::Down => DispatchKeyEventType::KeyDown,
            KeyPhase::Up => DispatchKeyEventType::KeyUp,
        };
        let mut builder = DispatchKeyEventParams::builder()
            .r#type(event_type)
            .key(event.key.clone())
            .code(event.code.clone())
            .modifiers(event.modifiers);
        if let Some(vk) = event.windows_virtual_key_code {
            builder = builder.windows_virtual_key_code(vk);
        }
        if let Some(text) = &event.text {
            builder = builder.text(text.clone()).unmodified_text(text.clone());
        }
        if !event.commands.is_empty() {
            builder = builder.commands(event.commands.iter().map(|command| command.to_string()));
        }
        self.page
            .execute(
                builder
                    .build()
                    .map_err(|error| anyhow!("failed to build key event: {error}"))?,
            )
            .await
            .with_context(|| format!("failed to dispatch {} key event", event.key))?;
        Ok(())
    }

    /// Clears an element by stable Chromium backend node id, dispatching input/change events.
    pub async fn clear_backend_node_id(&self, backend_node_id: i64) -> Result<()> {
        let element = self
            .current_element_by_backend_node_id(backend_node_id)
            .await?;

        self.page
            .execute(
                FocusParams::builder()
                    .backend_node_id(element.backend_node_id)
                    .build(),
            )
            .await
            .with_context(|| format!("failed to focus backend node id {backend_node_id}"))?;

        self.eval(
            r#"
                (() => {
                    const el = document.activeElement;
                    if (!el) return false;
                    if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
                        // React patches the INSTANCE value setter to track values, so a
                        // direct `el.value = ''` makes its tracker conclude nothing
                        // changed: the input event is ignored and the controlled
                        // component keeps the old text. Go through the prototype's
                        // native setter to get past it.
                        const proto = el instanceof HTMLTextAreaElement
                            ? window.HTMLTextAreaElement.prototype
                            : window.HTMLInputElement.prototype;
                        const desc = Object.getOwnPropertyDescriptor(proto, 'value');
                        try {
                            desc.set.call(el, '');
                        } catch (e) {
                            el.value = '';
                        }
                    } else if ('value' in el) {
                        // Web components and <select> keep their own setter; the
                        // HTMLInputElement one throws Illegal invocation on them.
                        el.value = '';
                    } else {
                        el.textContent = '';
                    }
                    el.dispatchEvent(new Event('input', { bubbles: true }));
                    el.dispatchEvent(new Event('change', { bubbles: true }));
                    return true;
                })()
                "#,
        )
        .await
        .context("failed to clear focused element")?;

        Ok(())
    }

    /// Selects an option in a native `<select>` element by value, label text,
    /// or index.
    ///
    /// Native `<select>` dropdowns cannot be operated by synthetic mouse clicks
    /// under CDP: the popup requires a real user gesture flag that
    /// `Input.dispatchMouseEvent` doesn't satisfy, so the option list never
    /// renders and no option is ever chosen. Typing doesn't work either —
    /// `InsertText` rejects `<select>` and the per-character `Char` key-event
    /// fallback can't emit ArrowDown/Enter.
    ///
    /// Instead this focuses the element (via CDP `Focus`, like
    /// `clear_backend_node_id`) and evaluates a script that sets the value
    /// through the DOM property and dispatches the framework-facing
    /// `input`/`change`/`blur` events. The script combines two proven patterns:
    /// (1) the React prototype-setter bypass from `clear_backend_node_id`
    /// (`Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')
    /// .set.call(...)`) so React-controlled selects don't revert, and (2) the
    /// triple-set + event sequence from the Python watchdog's select handler
    /// (`default_action_watchdog.py`), which is what makes Vue/Svelte controlled
    /// selects see the change.
    pub async fn select_option_backend_node_id(
        &self,
        backend_node_id: i64,
        value: Option<&str>,
        label: Option<&str>,
        option_index: Option<usize>,
    ) -> Result<SelectOptionOutcome> {
        let element = self
            .current_element_by_backend_node_id(backend_node_id)
            .await?;

        self.page
            .execute(
                FocusParams::builder()
                    .backend_node_id(element.backend_node_id)
                    .build(),
            )
            .await
            .with_context(|| format!("failed to focus backend node id {backend_node_id}"))?;

        // Inject the requested selectors as JSON literals (serde_json::to_string
        // escapes safely), or `undefined` when absent so the JS `||` chain skips
        // them. Exactly one of value/label/option_index is expected to be Some.
        let value_literal = match value {
            Some(v) => serde_json::to_string(v)?,
            None => "undefined".to_owned(),
        };
        let label_literal = match label {
            Some(l) => serde_json::to_string(l)?,
            None => "undefined".to_owned(),
        };
        let index_literal = match option_index {
            Some(i) => i.to_string(),
            None => "undefined".to_owned(),
        };
        let script = format!(
            r#"
            (() => {{
                const valueArg = {value_literal};
                const labelArg = {label_literal};
                const indexArg = {index_literal};
                const el = document.activeElement;
                if (!el) return {{ ok: false, error: "no active element" }};
                if (el.tagName.toLowerCase() !== "select") {{
                    return {{ ok: false, error: "element is " + el.tagName + ", not a <select>" }};
                }}
                const select = el;
                if (select.disabled) return {{ ok: false, error: "select element is disabled" }};
                const options = Array.from(select.options);

                const findByValue = (v) => options.find(o => o.value === v);
                const findByLabel = (l) => {{
                    const lower = String(l).trim().toLowerCase();
                    return options.find(o => o.text.trim().toLowerCase() === lower)
                        || options.find(o => o.text.trim().toLowerCase().includes(lower));
                }};
                const findByIndex = (i) => options[i] || null;

                let target = null;
                if (valueArg !== undefined) target = findByValue(valueArg);
                if (!target && labelArg !== undefined) target = findByLabel(labelArg);
                if (!target && indexArg !== undefined) target = findByIndex(indexArg);

                if (!target) {{
                    return {{
                        ok: false,
                        error: "no matching option",
                        available: options.map(o => ({{ value: o.value, text: o.text.trim() }}))
                    }};
                }}
                if (target.disabled || target.parentElement.disabled) {{
                    return {{ ok: false, error: "option is disabled" }};
                }}

                // 1. Focus (already focused via CDP, but some frameworks re-check).
                select.focus();

                // 2. Set the value three ways for maximum framework compatibility.
                // 2a. Native prototype setter bypass (React patches the instance
                //     value setter on controlled components; going through the
                //     prototype's native setter defeats the patch, same trick as
                //     clear_backend_node_id for inputs).
                const proto = window.HTMLSelectElement.prototype;
                const desc = Object.getOwnPropertyDescriptor(proto, "value");
                try {{ desc.set.call(select, target.value); }} catch (e) {{ select.value = target.value; }}
                // 2b. option.selected + selectedIndex (the Python watchdog's
                //     triple-set, reliable for Vue/Svelte).
                target.selected = true;
                select.selectedIndex = target.index;

                // 3. Dispatch input + change + blur. bubbles:true + cancelable:true
                //    so framework listeners and validators fire (clear_backend_node_id
                //    omits cancelable; the watchdog includes it).
                select.dispatchEvent(new Event("input", {{ bubbles: true, cancelable: true }}));
                select.dispatchEvent(new Event("change", {{ bubbles: true, cancelable: true }}));
                select.blur();

                // 4. Verify the value stuck — React/Vue can revert a programmatic
                //    write on the next tick if the setter bypass missed.
                if (select.value !== target.value) {{
                    return {{
                        ok: false,
                        error: "selection reverted by page framework",
                        reverted: true,
                        finalValue: select.value,
                        expectedValue: target.value
                    }};
                }}

                return {{ ok: true, value: select.value, label: target.text.trim() }};
            }})()
            "#
        );

        let result = self
            .eval(script)
            .await
            .context("failed to evaluate select option script")?
            .into_value::<serde_json::Value>()
            .context("failed to decode select option result")?;

        let ok = result.get("ok").and_then(serde_json::Value::as_bool) == Some(true);
        if ok {
            return Ok(SelectOptionOutcome {
                selected: true,
                value: result
                    .get("value")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                label: result
                    .get("label")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            });
        }

        // Build a useful error. For "no matching option" include the available
        // options so the caller can retry with a valid value/label.
        let error = result
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown select error")
            .to_owned();
        if let Some(available) = result
            .get("available")
            .and_then(serde_json::Value::as_array)
        {
            let opts: Vec<String> = available
                .iter()
                .map(|o| {
                    let v = o
                        .get("value")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let t = o
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    format!("{t:?} (value {v:?})")
                })
                .collect();
            return Err(anyhow!("{error}; available options: {}", opts.join(", ")));
        }
        if let Some(final_value) = result.get("finalValue").and_then(serde_json::Value::as_str) {
            return Err(anyhow!("{error} (final value: {final_value})"));
        }
        Err(anyhow!(error))
    }

    /// Resolves `href` as a browser URL using the page's current base URI.
    pub async fn resolve_url(&self, href: &str) -> Result<String> {
        let script = format!(
            "new URL({}, document.baseURI).href",
            serde_json::to_string(href)?
        );
        self.eval(script)
            .await
            .context("failed to resolve URL")?
            .into_value()
            .context("failed to decode resolved URL")
    }

    async fn dispatch_mouse_event(
        &self,
        event_type: DispatchMouseEventType,
        x: f64,
        y: f64,
    ) -> Result<()> {
        let buttons = if event_type == DispatchMouseEventType::MousePressed {
            1
        } else {
            0
        };
        self.page
            .execute(
                DispatchMouseEventParams::builder()
                    .r#type(event_type)
                    .x(x)
                    .y(y)
                    .button(MouseButton::Left)
                    .buttons(buttons)
                    .click_count(1)
                    .build()
                    .map_err(|error| anyhow!("failed to build mouse event: {error}"))?,
            )
            .await
            .context("failed to dispatch mouse event")?;
        Ok(())
    }

    async fn dispatch_text_as_key_events(&self, text: &str) -> Result<()> {
        for char in text.chars() {
            let text = char.to_string();
            self.page
                .execute(
                    DispatchKeyEventParams::builder()
                        .r#type(DispatchKeyEventType::Char)
                        .text(text.clone())
                        .unmodified_text(text)
                        .build()
                        .map_err(|error| anyhow!("failed to build key event: {error}"))?,
                )
                .await
                .context("failed to dispatch key event")?;
        }

        Ok(())
    }
}

fn short_tab_id(target_id: &str) -> String {
    target_id
        .chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}

/// Focus emulation makes every page we touch believe it has focus until the
/// connection drops. That is free in a browser nobody is looking at (one we
/// launched, or a headless one we attached to) and wrong in someone's own Chrome,
/// where it would mark messages read and mute notifications in tabs they left.
fn wants_focus_emulation(attached: bool, user_agent: &str) -> bool {
    // `Browser.getVersion` says "Chrome/…" even for headless; only the user agent tells.
    !attached || user_agent.contains("HeadlessChrome")
}

fn page_by_ref(pages: Vec<Page>, tab_ref: &str) -> Option<Page> {
    // Match by full target id or the documented 4-char short id first, so a tab
    // whose short id happens to be numeric is never mistaken for a position.
    if let Some(page) = pages.iter().find(|page| {
        let target_id = page.target_id();
        let target_id = target_id.as_ref();
        target_id == tab_ref || short_tab_id(target_id) == tab_ref
    }) {
        return Some(page.clone());
    }

    // Fall back to a 0-based positional index only when no id matched.
    if let Ok(index) = tab_ref.parse::<usize>() {
        return pages.get(index).cloned();
    }

    None
}

#[cfg(all(test, feature = "live-chrome"))]
mod live_tests;

#[cfg(all(test, feature = "live-chrome"))]
mod session_tests;

#[cfg(test)]
mod focus_scope_tests {
    use super::wants_focus_emulation;

    #[test]
    fn focus_emulation_is_for_browsers_nobody_is_watching() {
        let headless =
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 HeadlessChrome/131.0.0.0";
        let headed = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0.0.0";
        assert!(wants_focus_emulation(false, headed));
        assert!(wants_focus_emulation(true, headless));
        assert!(!wants_focus_emulation(true, headed));
        assert!(!wants_focus_emulation(true, ""));
    }
}
