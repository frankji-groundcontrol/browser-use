//! Sharing the browser and its active tab with the Python REPL, which has its own connection.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, PoisonError, RwLock,
};

use anyhow::{anyhow, Result};
use bu_cdp::{BrowserKind, BrowserLaunchOptions, BrowserPage, DialogSwitch, UrlPolicy};

use crate::{ActorHandle, BrowserActor, Command};

/// State callers read or set without queueing behind a running command.
#[derive(Debug, Clone, Default)]
pub(crate) struct Shared {
    policy: Arc<RwLock<UrlPolicy>>,
    page_changed: Arc<AtomicBool>,
    dialogs: Arc<Mutex<Dialogs>>,
}

#[derive(Debug, Default)]
struct Dialogs {
    held: bool,
    /// Of the browser in use.
    switch: Option<DialogSwitch>,
}

impl Shared {
    pub fn publish(&self, policy: &UrlPolicy) {
        *self.policy.write().unwrap_or_else(PoisonError::into_inner) = policy.clone();
    }

    pub fn take_page_changed(&self) -> bool {
        self.page_changed.swap(false, Ordering::SeqCst)
    }

    /// Applies the choice in force to a browser that was just launched, and later ones to it.
    pub fn watch_dialogs(&self, switch: DialogSwitch) {
        let mut dialogs = self.dialogs.lock().unwrap_or_else(PoisonError::into_inner);
        switch.accept(!dialogs.held);
        dialogs.switch = Some(switch);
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

    /// Whether JavaScript dialogs stay open for the caller to answer. Otherwise they are accepted
    /// as they open; letting go accepts one still open. Does not queue: a dialog can be what the
    /// running command is waiting for.
    pub fn hold_dialogs(&self, held: bool) {
        let dialogs = &self.shared.dialogs;
        let mut dialogs = dialogs.lock().unwrap_or_else(PoisonError::into_inner);
        dialogs.held = held;
        if let Some(switch) = &dialogs.switch {
            switch.accept(!held);
        }
    }

    /// The REPL opened this tab, so its dialogs are ours, also in someone else's browser.
    pub fn opened_tab(&self, target_id: &str) {
        let dialogs = &self.shared.dialogs;
        let dialogs = dialogs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(switch) = &dialogs.switch {
            switch.add_tab(target_id);
        }
    }

    /// Tells the actor that somebody else acted on the page, so an element index from an earlier
    /// snapshot is looked up again instead of hitting an old node.
    pub fn mark_page_changed(&self) {
        self.shared.page_changed.store(true, Ordering::SeqCst);
    }
}

impl BrowserActor {
    pub(crate) async fn debug_target(&mut self, adopt: bool) -> Result<DebugTarget> {
        if let Err(error) = self.active_session().await {
            let reason = format!("{error:#}");
            let reason: String = reason.split_whitespace().collect::<Vec<_>>().join(" ");
            let reason: String = reason.chars().take(300).collect();
            return Err(if BrowserLaunchOptions::from_env().cdp_url.is_some() {
                anyhow!("No browser to drive: the Chrome at BROWSER_USE_CDP_URL could not be attached: {reason}")
            } else {
                anyhow!("No browser to drive: this server's own Chromium could not start: {reason}. Install Google Chrome or Chromium on this machine (or run `uvx playwright install chromium`).")
            });
        }
        let page = match adopt {
            // Even while a dialog of its user holds it: a cell can answer that.
            true => Some(self.active_tab().await?),
            false => self.page.clone(),
        };
        let session = self.session.as_ref();
        let session = session.ok_or_else(|| anyhow!("the browser closed while it was starting"))?;
        Ok(DebugTarget {
            websocket_url: session.websocket_url().await,
            target_id: page.as_ref().map(BrowserPage::target_id),
            browser: session.kind(),
            focus_emulation: session.emulates_focus(),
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
            self.page = None;
            self.selector_cache.clear();
        }
        if let Some(target_id) = target_id.filter(|tab| Some(tab) != active.as_ref()) {
            self.page = Some(session.page_by_target(&target_id).await?);
            self.selector_cache.clear();
        }
        if let Some(page) = &self.page {
            if navigated.contains(&page.target_id()) {
                page.catch_up().await;
            }
        }
        Ok(())
    }
}
