//! The current tab, also when it went away without a command that closes it: a sign-in window that
//! is done, a tab its user closed.

use anyhow::{bail, Context, Result};
use bu_cdp::{BrowserPage, TabInfo};

use crate::BrowserActor;

impl BrowserActor {
    /// The current tab. When it has closed, another one takes its place, which the next reply says.
    pub(crate) async fn active_tab(&mut self) -> Result<BrowserPage> {
        self.active_session().await?;
        self.note_closed_tab().await?;
        if let Some(page) = self.page.clone() {
            return Ok(page);
        }
        // Adopt Chromium's existing initial page instead of opening a second tab.
        let session = self.session.as_ref().context("the browser is gone")?;
        let page = session.primary_page().await?;
        self.page = Some(page.clone());
        Ok(page)
    }

    /// The current tab for input, which was meant for the page the caller has seen last. When that
    /// tab has closed this fails, once.
    pub(crate) async fn tab_for_input(&mut self) -> Result<BrowserPage> {
        let page = self.unjudged_tab_for_input().await?;
        self.guard_page_url(&page).await?;
        Ok(page)
    }

    /// [`Self::tab_for_input`], whose page the URL policy still has to judge.
    pub(crate) async fn unjudged_tab_for_input(&mut self) -> Result<BrowserPage> {
        self.active_session().await?;
        if let Some(line) = self.leave_closed_tab().await? {
            bail!("nothing was sent: {line}. Call browser_get_state before you act on it");
        }
        let page = self.active_page().await?;
        self.chosen.insert(page.target_id());
        Ok(page)
    }

    pub(crate) async fn list_tabs(&mut self) -> Result<Vec<TabInfo>> {
        if self.session.is_some() {
            self.active_session().await?;
        }
        self.note_closed_tab().await?;
        self.tabs().await
    }

    pub(crate) async fn note_closed_tab(&mut self) -> Result<()> {
        let line = self.leave_closed_tab().await?;
        if let (Some(line), Some(session)) = (line, &self.session) {
            session.note(format!("[{line}]"));
        }
        Ok(())
    }

    /// Goes on in another tab when the current one has closed, and says so.
    async fn leave_closed_tab(&mut self) -> Result<Option<String>> {
        let Some(session) = &self.session else {
            return Ok(None);
        };
        let closed = match (&self.page, &self.closed) {
            (Some(page), _) if session.has_tab(page).await? => {
                self.closed = None;
                return Ok(None);
            }
            (Some(page), _) | (None, Some(page)) => page.clone(),
            (None, None) => return Ok(None),
        };
        let page = session.tab_after(&closed, &self.chosen).await?;
        let line = format!(
            "tab {}, which was the current one, has closed; tab {} is the current one now",
            closed.short_id(),
            page.short_id()
        );
        self.page = Some(page);
        self.closed = None;
        Ok(Some(line))
    }
}
