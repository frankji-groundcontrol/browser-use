//! Refuses a page the URL policy forbids before its request leaves the browser, whoever asked for
//! it: a link, a script, a redirect, a popup, a Python cell. Follows upstream's `Guard`
//! (`browser_use/domains.py`).
//!
//! While the policy restricts anything, Chrome holds each request for a document until it is answered
//! here. A refused one is aborted, so the tab keeps the page it had. Chrome stops asking when the
//! connection ends. A page that commits without a request (prefetched, prerendered, from the
//! back/forward cache or from its own service worker) is left to the checks after the fact.

use std::{
    collections::{HashSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use chromiumoxide::{
    cdp::browser_protocol::{
        fetch::{
            ContinueRequestParams, DisableParams, EnableParams, EventRequestPaused,
            FailRequestParams, RequestPattern, RequestStage,
        },
        network::{ErrorReason, ResourceType},
        page::FrameId,
        target::{EventTargetCreated, GetTargetInfoParams, TargetId},
    },
    listeners::EventStream,
    page::Page,
    Command,
};
use futures_util::{future::join_all, StreamExt};

use crate::{
    page_events::{PageEvents, SharedBrowser},
    repl::page_of,
    BrowserSession, UrlPolicy,
};

const MAX_URL_CHARS: usize = 120;
/// Refusals remembered for whoever waits for the navigation they ended.
const MAX_REFUSALS: usize = 20;
const SWITCH_BUDGET: Duration = Duration::from_secs(5);

/// Clones share one guard.
#[derive(Debug, Clone)]
pub struct NavGuard(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    browser: Weak<SharedBrowser>,
    /// Somebody else's browser: only the tabs we opened are guarded, and their popups.
    attached: bool,
    /// Those tabs by id, from before they are guarded. Never forgotten: a popup can be heard of
    /// after its opener has closed.
    opened: Mutex<HashSet<String>>,
    /// Where refusals are told.
    events: PageEvents,
    policy: Mutex<UrlPolicy>,
    scopes: Mutex<Vec<Scope>>,
    refusals: Mutex<VecDeque<Refusal>>,
}

/// Whose requests one `Fetch.enable` holds.
#[derive(Debug, Clone)]
enum Scope {
    /// Those of every tab, also of one that opens later.
    Browser(Weak<SharedBrowser>),
    Tab(Page),
}

#[derive(Debug)]
struct Refusal {
    at: Instant,
    tab: String,
    /// The `loaderId` that `Page.navigate` answers with. Chrome names none for a tab's first page.
    navigation: Option<String>,
    text: String,
}

impl Refusal {
    fn notice(&self) -> String {
        format!("[{}]", self.text)
    }
}

impl NavGuard {
    pub(crate) fn new(browser: Weak<SharedBrowser>, attached: bool, events: PageEvents) -> Self {
        Self(Arc::new(Shared {
            browser,
            attached,
            opened: Mutex::default(),
            events,
            policy: Mutex::default(),
            scopes: Mutex::default(),
            refusals: Mutex::default(),
        }))
    }

    /// Listens to a browser that was just launched, or attached to.
    pub(crate) async fn start(&self) {
        if !self.0.attached {
            return self.watch(Scope::Browser(self.0.browser.clone())).await;
        }
        let Some(browser) = self.0.browser.upgrade() else {
            return;
        };
        let browser = browser.read().await;
        let Ok(mut created) = browser.event_listener::<EventTargetCreated>().await else {
            return;
        };
        let guard = self.clone();
        tokio::spawn(async move {
            while let Some(event) = created.next().await {
                let tab = event.target_info.target_id.inner().clone();
                let opener = event.target_info.opener_id.as_ref();
                let mut opened = lock(&guard.0.opened);
                if opener.is_some_and(|opener| opened.contains(opener.inner())) {
                    opened.insert(tab.clone());
                    // Each on its own: one that has closed again is waited for in vain.
                    let guard = guard.clone();
                    tokio::spawn(async move { guard.add_tab(&tab).await });
                }
            }
        });
    }

    /// Guards a tab we opened, also one that another client of ours did. It is guarded on return.
    pub async fn add_tab(&self, target_id: &str) {
        if self.holds(target_id) {
            return;
        }
        lock(&self.0.opened).insert(target_id.to_owned());
        if let Some(page) = page_of(&self.0.browser, target_id).await {
            self.watch(Scope::Tab(page)).await;
        }
    }

    async fn watch(&self, scope: Scope) {
        let Ok(mut paused) = scope.paused().await else {
            return;
        };
        self.scopes().push(scope.clone());
        let (guard, watched) = (self.clone(), scope.clone());
        tokio::spawn(async move {
            while let Some(event) = paused.next().await {
                // Each on its own, so that none waits for the answer to another.
                tokio::spawn(guard.clone().answer(watched.clone(), event));
            }
            // The tab is gone.
            if let Scope::Tab(page) = watched {
                let id = page.target_id().inner();
                guard.scopes().retain(|scope| !scope.is_tab(id));
            }
        });
        self.switch(&scope).await;
    }

    /// From now on no guarded tab opens a page that `policy` forbids.
    pub async fn set_policy(&self, policy: UrlPolicy) {
        *lock(&self.0.policy) = policy;
        let scopes = self.scopes().clone();
        join_all(scopes.iter().map(|scope| self.switch(scope))).await;
    }

    /// Interception costs a round trip per page, so it is on only while there is something to refuse.
    async fn switch(&self, scope: &Scope) {
        let on = !lock(&self.0.policy).is_unrestricted();
        let switched = async {
            if !on {
                return scope.execute(DisableParams::default()).await.map(drop);
            }
            let documents = RequestPattern::builder()
                .url_pattern("*")
                .resource_type(ResourceType::Document)
                .request_stage(RequestStage::Request)
                .build();
            let enable = EnableParams::builder().pattern(documents).build();
            scope.execute(enable).await.map(drop)
        };
        if !matches!(
            tokio::time::timeout(SWITCH_BUDGET, switched).await,
            Ok(Ok(()))
        ) {
            tracing::warn!(on, "the browser did not switch request interception; the URL policy is checked after pages load");
        }
    }

    async fn answer(self, scope: Scope, event: Arc<EventRequestPaused>) {
        let id = event.request_id.clone();
        let fragment = event.request.url_fragment.as_deref().unwrap_or_default();
        let url = format!("{}{fragment}", event.request.url);
        let why = lock(&self.0.policy).blocked(&url);
        let why = match why {
            Some(why) if scope.is_main_frame(&event.frame_id).await => why,
            _ => {
                let _ = scope.execute(ContinueRequestParams::new(id)).await;
                return;
            }
        };
        let shown: String = url.chars().take(MAX_URL_CHARS).collect();
        let tab = event.frame_id.inner().clone();
        let navigation = event.network_id.as_ref().map(|id| id.inner().clone());
        // Before the answer: the command that it ends returns right after.
        self.refuse(Refusal {
            at: Instant::now(),
            tab: tab.clone(),
            navigation: navigation.clone(),
            text: format!("{why}. The browser did not load {shown}"),
        });
        let refused = FailRequestParams::new(id, ErrorReason::Aborted);
        if scope.execute(refused).await.is_err() {
            // The policy was lifted in between, or the tab has closed.
            self.take(&tab, navigation.as_deref());
        }
    }

    fn refuse(&self, refusal: Refusal) {
        self.0.events.note(refusal.notice());
        let mut refusals = lock(&self.0.refusals);
        if refusals.len() == MAX_REFUSALS {
            refusals.pop_front();
        }
        refusals.push_back(refusal);
    }

    /// Why this navigation of the tab was refused, for the caller who started it. No notice repeats it.
    pub fn take(&self, tab: &str, navigation: Option<&str>) -> Option<String> {
        self.take_first(|known| known.tab == tab && known.navigation.as_deref() == navigation)
    }

    /// As [`Self::take`], for a navigation that Chrome gave no id: the first one refused in the tab
    /// since `then`.
    pub(crate) fn take_since(&self, tab: &str, then: Instant) -> Option<String> {
        self.take_first(|known| known.tab == tab && known.at >= then)
    }

    fn take_first(&self, wanted: impl Fn(&Refusal) -> bool) -> Option<String> {
        let mut refusals = lock(&self.0.refusals);
        let at = refusals.iter().position(wanted)?;
        let refusal = refusals.remove(at)?;
        self.0.events.unnote(&refusal.notice());
        Some(refusal.text)
    }

    /// Whether a page for this tab was refused lately.
    pub fn refused(&self, tab: &str) -> bool {
        lock(&self.0.refusals).iter().any(|known| known.tab == tab)
    }

    /// Whether no forbidden page can load in this tab.
    pub fn holds(&self, target_id: &str) -> bool {
        !self.0.attached || self.scopes().iter().any(|scope| scope.is_tab(target_id))
    }

    pub(crate) fn browser(&self) -> Option<Arc<SharedBrowser>> {
        self.0.browser.upgrade()
    }

    fn scopes(&self) -> MutexGuard<'_, Vec<Scope>> {
        lock(&self.0.scopes)
    }
}

impl Scope {
    async fn execute<T: Command>(&self, command: T) -> Result<T::Response> {
        let answer = match self {
            Self::Browser(browser) => {
                let browser = browser.upgrade().context("the browser is gone")?;
                let browser = browser.read().await;
                browser.execute(command).await
            }
            Self::Tab(page) => page.execute(command).await,
        };
        Ok(answer?.result)
    }

    async fn paused(&self) -> Result<EventStream<EventRequestPaused>> {
        Ok(match self {
            Self::Browser(browser) => {
                let browser = browser.upgrade().context("the browser is gone")?;
                let browser = browser.read().await;
                browser.event_listener().await?
            }
            Self::Tab(page) => page.event_listener().await?,
        })
    }

    fn is_tab(&self, target_id: &str) -> bool {
        matches!(self, Self::Tab(page) if page.target_id().inner() == target_id)
    }

    /// Whether a frame fills a tab, whose target then has the same id. Frames inside a page may load
    /// anything, as upstream.
    async fn is_main_frame(&self, frame: &FrameId) -> bool {
        match self {
            Self::Browser(_) => {
                let target = GetTargetInfoParams {
                    target_id: Some(TargetId::from(frame.inner().clone())),
                };
                let info = self.execute(target).await;
                info.is_ok_and(|info| info.target_info.r#type == "page")
            }
            Self::Tab(_) => self.is_tab(frame.inner()),
        }
    }
}

impl BrowserSession {
    /// From now on no tab of ours opens a page that `policy` forbids.
    pub async fn set_policy(&self, policy: UrlPolicy) {
        self.guard.set_policy(policy).await;
    }

    pub fn nav_guard(&self) -> NavGuard {
        self.guard.clone()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(all(test, feature = "live-chrome"))]
mod tests;
