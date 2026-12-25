//! What a second DevTools client on the same browser (the Python REPL) needs from a session.

use anyhow::Result;
use chromiumoxide::cdp::browser_protocol::target::TargetId;

use crate::{BrowserPage, BrowserSession};

/// Whose browser a session drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserKind {
    /// Launched here, on a throwaway profile.
    Own,
    /// Launched here, on the caller's profile directory.
    Profile,
    /// Already running; the session attached to it.
    Attached,
}

impl BrowserSession {
    /// The browser-level WebSocket. It can carry a token: never log or show it.
    pub async fn websocket_url(&self) -> String {
        self.browser.lock().await.websocket_address().clone()
    }

    /// Whose browser this is.
    pub fn kind(&self) -> BrowserKind {
        match (self.attached, &self.scratch_user_data_dir) {
            (true, _) => BrowserKind::Attached,
            (false, Some(_)) => BrowserKind::Own,
            (false, None) => BrowserKind::Profile,
        }
    }

    /// Whether pages driven here believe they have focus.
    pub fn emulates_focus(&self) -> bool {
        self.focus_emulation
    }

    /// The page with exactly this target id, waiting for one another client just opened.
    pub async fn page_by_target(&self, target_id: &str) -> Result<BrowserPage> {
        for _ in 0..80 {
            let page = self
                .browser
                .lock()
                .await
                .get_page(TargetId::from(target_id.to_owned()))
                .await;
            if let Ok(page) = page {
                return Ok(self.driven(page).await);
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        anyhow::bail!("tab {target_id} did not become available")
    }

    /// Drops the memory of sensitive fields of a tab that shows a new document, as
    /// [`BrowserPage::navigate`] does: its node ids belong to other nodes now.
    pub fn forget_sensitive_nodes(&self, target_id: &str) {
        self.sensitive_nodes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(target_id);
    }
}

impl BrowserPage {
    /// Waits, up to a second, until this connection has seen the document another client navigated
    /// to. The URL policy judges the URL cached here, so a stale one would refuse a good page.
    pub async fn catch_up(&self) {
        let same = async {
            loop {
                let seen = self.page.url().await.ok().flatten();
                let shown = self.eval("location.href").await;
                if shown.ok().and_then(|url| url.into_value().ok()) == seen {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), same).await;
    }
}
