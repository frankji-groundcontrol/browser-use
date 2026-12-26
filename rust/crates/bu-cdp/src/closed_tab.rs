//! What takes the place of a tab that has closed.

use std::collections::HashSet;

use anyhow::{Context, Result};

use crate::{short_tab_id, BrowserPage, BrowserSession};

/// Whether a command failed because its tab has closed.
pub(crate) fn has_closed(error: &anyhow::Error) -> bool {
    // What chromiumoxide says of a command under way, and of the next one.
    ["the tab has closed", "send failed because receiver is gone"]
        .contains(&error.root_cause().to_string().as_str())
}

/// The end of a click or a key, whose start has arrived. The page can close the tab meanwhile.
pub(crate) fn unless_closed(sent: Result<()>) -> Result<()> {
    match sent {
        Err(error) if has_closed(&error) => Ok(()),
        sent => sent,
    }
}

impl BrowserSession {
    /// Whether the tab is still there.
    pub async fn has_tab(&self, page: &BrowserPage) -> Result<bool> {
        let pages = self.browser.read().await.pages().await;
        let pages = pages.context("failed to list Chromium pages")?;
        Ok(pages
            .iter()
            .any(|open| open.target_id() == page.page.target_id()))
    }

    /// The tab to go on in after `closed`: the one that opened it, which Chrome shows again too, or
    /// else any. In somebody else's browser only a tab that is ours or was `chosen`, or else a new
    /// one, since the others are theirs.
    pub async fn tab_after(
        &self,
        closed: &BrowserPage,
        chosen: &HashSet<String>,
    ) -> Result<BrowserPage> {
        let mine = |id: &str| self.guard.holds(id) || chosen.contains(id);
        let opener = closed.page.opener_id().as_ref().map(|id| id.inner());
        if let Some(opener) = opener.filter(|id| mine(id)) {
            if let Ok(page) = self.tab(opener).await {
                return Ok(page);
            }
        }
        if !self.attached {
            // Not `primary_page`, which waits for the first tab of a browser that has just started.
            if let Some(page) = self.first_page().await? {
                page.activate().await?;
                return Ok(page);
            }
        } else {
            let pages = self.browser.read().await.pages().await;
            let pages = pages.context("failed to list Chromium pages")?;
            if let Some(page) = pages
                .into_iter()
                .find(|page| mine(page.target_id().inner()))
            {
                return Ok(self.driven(page).await);
            }
        }
        self.new_page().await
    }
}

impl BrowserPage {
    /// The id that [`crate::TabInfo::id`] names it by.
    pub fn short_id(&self) -> String {
        short_tab_id(self.page.target_id().inner())
    }
}
