//! What takes the place of a tab that has closed.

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
    /// else any. In somebody else's browser that is a new one, since the others are theirs.
    pub async fn tab_after(&self, closed: &BrowserPage) -> Result<BrowserPage> {
        if let Some(opener) = closed.page.opener_id() {
            if let Ok(page) = self.tab(opener.inner()).await {
                return Ok(page);
            }
        }
        if self.attached {
            return self.new_page().await;
        }
        let page = self.primary_page().await?;
        page.activate().await?;
        Ok(page)
    }
}

impl BrowserPage {
    /// The id that [`crate::TabInfo::id`] names it by.
    pub fn short_id(&self) -> String {
        short_tab_id(self.page.target_id().inner())
    }
}
