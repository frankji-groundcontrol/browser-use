//! Sharing the browser and its active tab with the Python REPL, which has its own connection.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock},
    time::Duration,
};

use anyhow::{anyhow, Result};
use bu_cdp::{
    BrowserKind, BrowserLaunchOptions, BrowserPage, BrowserSession, DialogSwitch, Downloads,
    NavGuard, UrlPolicy,
};
use serde_json::Value;

use crate::{ActorHandle, BrowserActor, Command};

/// Normally the actor is idle and this is not reached.
const RESTORE_WAIT: Duration = Duration::from_secs(1);

/// State callers read or set without queueing behind a running command.
#[derive(Debug, Clone, Default)]
pub(crate) struct Shared {
    policy: Arc<RwLock<UrlPolicy>>,
    browser: Arc<Mutex<InUse>>,
}

/// The browser in use, and who answers its dialogs.
#[derive(Debug, Default)]
struct InUse {
    /// A cell wants to answer them.
    held: bool,
    /// Tools at work that need them accepted, whatever a cell wants.
    tools: usize,
    dialogs: Option<DialogSwitch>,
    guard: Option<NavGuard>,
    /// Where it saves files, if it was launched here.
    downloads: Option<Downloads>,
}

impl InUse {
    fn apply(&self) {
        if let Some(dialogs) = &self.dialogs {
            dialogs.accept(!self.held || self.tools > 0);
        }
    }
}

impl Shared {
    pub fn publish(&self, policy: &UrlPolicy) {
        *self.policy.write().unwrap_or_else(PoisonError::into_inner) = policy.clone();
    }

    /// Applies the choice in force to a browser that was just launched, and later ones to it.
    pub fn watch(&self, session: &BrowserSession, downloads: Option<Downloads>) {
        let mut browser = self.browser();
        browser.dialogs = Some(session.dialog_switch());
        browser.guard = Some(session.nav_guard());
        browser.downloads = downloads;
        browser.apply();
    }

    fn browser(&self) -> MutexGuard<'_, InUse> {
        self.browser.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A tool at work on the browser. Dialogs are accepted until it is dropped.
#[derive(Debug)]
pub struct Driving(Shared);

impl Drop for Driving {
    fn drop(&mut self) {
        let mut browser = self.0.browser();
        browser.tools -= 1;
        browser.apply();
    }
}

/// Where and what the actor drives.
#[derive(Debug, Clone)]
pub struct DebugTarget {
    /// Browser-level WebSocket. It can carry a token: never log or show it.
    pub websocket_url: String,
    /// The active tab, if there is one.
    pub target_id: Option<String>,
    pub browser: BrowserKind,
    /// Whether to emulate focus in the tabs driven.
    pub focus_emulation: bool,
    /// What to say about a browser that this one replaced, if that has not been said yet.
    pub lost: Option<&'static str>,
}

/// Whether this server drives somebody else's browser, also before it has attached to it.
pub fn attaches() -> bool {
    BrowserLaunchOptions::from_env().cdp_url.is_some()
}

impl ActorHandle {
    /// The browser and its active tab, launching or attaching if needed. `adopt` takes the
    /// browser's existing tab when none is active yet. An error is one line for the model.
    pub async fn debug_target(&self, adopt: bool) -> Result<DebugTarget> {
        self.request(|reply| Command::DebugTarget { adopt, reply })
            .await
    }

    /// Follows the REPL: makes `target_id` the active tab, lets go of `closed` tabs, and forgets
    /// what was known about the fields of tabs that `navigated`.
    pub async fn adopt_target(
        &self,
        target_id: Option<String>,
        closed: Vec<String>,
        navigated: Vec<String>,
    ) -> Result<()> {
        self.request(|reply| Command::AdoptTarget {
            target_id,
            closed,
            navigated,
            reply,
        })
        .await
    }

    /// The URL access policy in force now, without waiting for a running command.
    pub fn policy(&self) -> UrlPolicy {
        let policy = self.shared.policy.read();
        policy.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Puts a policy back in force at once. A command that is still running, or was sent before,
    /// ends under the one it found. [`Self::set_policy`] would wait for it.
    pub async fn restore_policy(&self, policy: UrlPolicy) {
        self.shared.publish(&policy);
        if let Some(guard) = self.nav_guard() {
            guard.set_policy(policy.clone()).await;
        }
        // The actor's own copy, before any later command.
        let actor = self.clone();
        let queued = tokio::spawn(async move { actor.set_policy(policy).await });
        let _ = tokio::time::timeout(RESTORE_WAIT, queued).await;
    }

    /// Whether JavaScript dialogs stay open for the caller to answer. Otherwise they are accepted
    /// as they open; letting go accepts one still open. Does not queue: a dialog can be what the
    /// running command is waiting for.
    pub fn hold_dialogs(&self, held: bool) {
        let mut browser = self.shared.browser();
        browser.held = held;
        browser.apply();
    }

    /// Takes the dialogs from whoever holds them, for a tool that is about to drive the browser. Who
    /// asks to hold them meanwhile gets them when it is done.
    pub fn drive(&self) -> Driving {
        let mut browser = self.shared.browser();
        browser.held = false;
        browser.tools += 1;
        browser.apply();
        Driving(self.shared.clone())
    }

    /// The JavaScript dialogs open now, by target id: what `Page.javascriptDialogOpening` said.
    pub fn open_dialogs(&self) -> HashMap<String, Value> {
        let browser = self.shared.browser();
        let dialogs = browser.dialogs.as_ref();
        dialogs.map(DialogSwitch::open).unwrap_or_default()
    }

    /// Answers the dialog of a tab, for a client that attached to the tab too late to do it. False
    /// when there is none. Does not queue.
    pub async fn answer_dialog(&self, target: &str, accept: bool, text: Option<String>) -> bool {
        let dialogs = self.shared.browser().dialogs.clone();
        match dialogs {
            Some(dialogs) => dialogs.answer(target, accept, text).await,
            None => false,
        }
    }

    /// What pages did on their own, for the REPL that drives `tab`: the lines
    /// [`Self::take_notices`] would return. Does not queue.
    pub async fn page_notices(&self, tab: Option<&str>) -> Vec<String> {
        let dialogs = self.shared.browser().dialogs.clone();
        match dialogs {
            Some(dialogs) => dialogs.take_notices(tab).await,
            None => Vec::new(),
        }
    }

    /// The REPL opened this tab, so its dialogs are ours and the URL policy holds in it, also in
    /// someone else's browser. Before the REPL sends it anywhere.
    pub async fn opened_tab(&self, target_id: &str) {
        if let Some(dialogs) = &self.shared.browser().dialogs {
            dialogs.add_tab(target_id);
        }
        if let Some(guard) = self.nav_guard() {
            guard.add_tab(target_id).await;
        }
    }

    /// What refuses pages the policy forbids, once there is a browser.
    pub fn nav_guard(&self) -> Option<NavGuard> {
        self.shared.browser().guard.clone()
    }

    /// Where the browser saves files. `None` in one that somebody else started.
    pub fn downloads(&self) -> Option<Downloads> {
        self.shared.browser().downloads.clone()
    }
}

impl BrowserActor {
    pub(crate) async fn debug_target(&mut self, adopt: bool) -> Result<DebugTarget> {
        if let Err(error) = self.active_session().await {
            let reason = format!("{error:#}");
            let reason: String = reason.split_whitespace().collect::<Vec<_>>().join(" ");
            let reason: String = reason.chars().take(300).collect();
            return Err(if attaches() {
                anyhow!("No browser to drive: the Chrome at BROWSER_USE_CDP_URL could not be attached: {reason}")
            } else {
                anyhow!("No browser to drive: this server's own Chromium could not start: {reason}. Install Google Chrome or Chromium on this machine (or run `uvx playwright install chromium`).")
            });
        }
        // Even while a dialog of its user holds it: a cell can answer that. And even when it has
        // closed: the REPL never goes on in another tab without a word.
        let page = match self.page.clone() {
            None if adopt => Some(self.active_tab().await?),
            page => page,
        };
        let session = self.session.as_ref();
        let session = session.ok_or_else(|| anyhow!("the browser closed while it was starting"))?;
        Ok(DebugTarget {
            websocket_url: session.websocket_url().await,
            target_id: page.as_ref().map(BrowserPage::target_id),
            browser: session.kind(),
            focus_emulation: session.emulates_focus(),
            lost: self.lost.take(),
        })
    }

    pub(crate) async fn adopt_target(
        &mut self,
        target_id: Option<String>,
        closed: &[String],
        navigated: &[String],
    ) -> Result<()> {
        let Some(session) = self.session.as_ref() else {
            return Ok(());
        };
        for tab in navigated {
            session.forget_sensitive_nodes(tab);
        }
        let active = self.page.as_ref().map(BrowserPage::target_id);
        if active.as_ref().is_some_and(|tab| closed.contains(tab)) {
            self.closed = self.page.take();
        }
        if let Some(target_id) = target_id.filter(|tab| Some(tab) != active.as_ref()) {
            self.page = Some(session.page_by_target(&target_id).await?);
            self.chosen.insert(target_id);
        }
        if let Some(page) = &self.page {
            if navigated.contains(&page.target_id()) {
                page.catch_up().await;
            }
        }
        Ok(())
    }
}
