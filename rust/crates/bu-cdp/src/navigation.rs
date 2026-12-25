//! Opening pages and going back.

use std::{borrow::Cow, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use chromiumoxide::{
    cdp::browser_protocol::page::{
        EventFrameNavigated, EventNavigatedWithinDocument, GetNavigationHistoryParams,
        GetNavigationHistoryReturns, StopLoadingParams,
    },
    Command, Method,
};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::Value;
use url::{ParseError, Url};

use crate::BrowserPage;

/// Upstream's budgets: for a page to arrive, and then for it to load.
const COMMIT_BUDGET: Duration = Duration::from_secs(20);
const READINESS_BUDGET: Duration = Duration::from_secs(8);
const BACK_BUDGET: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);

/// `Page.navigate`. chromiumoxide 0.7's own type drops `isDownload` from the answer.
#[derive(Debug, Serialize)]
struct Navigate<'a> {
    url: &'a str,
}

impl Method for Navigate<'_> {
    fn identifier(&self) -> Cow<'static, str> {
        "Page.navigate".into()
    }
}

impl Command for Navigate<'_> {
    type Response = Value;
}

/// Refuses what Chrome would drop without a word: `example.com`, `localhost:3000/x`, an empty text.
pub fn require_full_url(url: &str) -> Result<()> {
    // A host with a port parses as a scheme with a path.
    let host_and_port = |url: &str| {
        let rest = url.split_once(':').map_or("", |(_, rest)| rest);
        let port = rest.split(['/', '?', '#']).next().unwrap_or_default();
        !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
    };
    ensure!(
        Url::parse(url) != Err(ParseError::RelativeUrlWithoutBase) && !host_and_port(url),
        "{:?} is not a full URL: start it with https:// (or http://)",
        url.chars().take(100).collect::<String>()
    );
    refuse_app_url(url)
}

/// The kinds of links Chrome opens itself. It hands any other to another app.
pub(crate) const BROWSER_SCHEMES: [&str; 15] = [
    "http",
    "https",
    "file",
    "data",
    "blob",
    "about",
    "javascript",
    "view-source",
    "filesystem",
    "devtools",
    "chrome",
    "chrome-extension",
    "chrome-untrusted",
    "edge",
    "brave",
];

/// Refuses a link that Chrome hands to another app, such as `ftp:` or `slack:`. It asks first, in a
/// prompt no command can see or close, and until the tab leaves the site its page gets no input.
pub fn refuse_app_url(url: &str) -> Result<()> {
    let Ok(url) = Url::parse(url) else {
        return Ok(());
    };
    ensure!(
        BROWSER_SCHEMES.contains(&url.scheme()),
        "{}: links open in another app, not in the browser",
        url.scheme()
    );
    Ok(())
}

impl BrowserPage {
    /// Navigates this page to `url`.
    ///
    /// `Ok(None)`: the page has loaded. `Ok(Some(status))`: it is there and usable, but never
    /// finished fetching every subresource, as with a hanging analytics beacon or a long-poll.
    /// `Err`: no page came, so the tab shows what it did before or Chrome's error page.
    pub async fn navigate(&self, url: &str) -> Result<Option<String>> {
        let mut navigated = self.page.event_listener::<EventFrameNavigated>().await?;
        let committed = async {
            while let Some(event) = navigated.next().await {
                if event.frame.parent_id.is_none() {
                    return;
                }
            }
            std::future::pending().await
        };
        let mut moved = self
            .page
            .event_listener::<EventNavigatedWithinDocument>()
            .await?;
        // Resolves at the `load` event, or at once when no document follows.
        let loaded = self.page.execute(Navigate { url });
        tokio::pin!(loaded);
        let answer = tokio::select! {
            answer = &mut loaded => answer,
            () = committed => match tokio::time::timeout(READINESS_BUDGET, &mut loaded).await {
                Ok(answer) => answer,
                Err(_) => {
                    self.forget_sensitive_nodes();
                    let _ = self.page.execute(StopLoadingParams::default()).await;
                    return Ok(Some(format!(
                        "page did not finish loading within {}s; the DOM is committed and usable but some subresources are still pending",
                        READINESS_BUDGET.as_secs()
                    )));
                }
            },
            () = tokio::time::sleep(COMMIT_BUDGET) => {
                // Or a late answer would replace whatever the caller does next.
                let _ = self.page.execute(StopLoadingParams::default()).await;
                bail!(
                    "{url} sent no page within {}s; the tab still shows the one it had",
                    COMMIT_BUDGET.as_secs()
                )
            }
        };
        let answer = answer
            .with_context(|| format!("failed to navigate to {url}"))?
            .result;
        if answer["errorText"] == "net::ERR_ABORTED" {
            let tab = self.page.target_id().inner();
            if let Some(refusal) = self.guard.take(tab, answer["loaderId"].as_str()) {
                bail!("navigation blocked by security policy: {refusal}");
            }
        }
        match answer["errorText"].as_str() {
            Some("net::ERR_ABORTED") if answer["isDownload"] == true => bail!(
                "{url} is a file, not a page: its download has started, and the tab still shows \
                 the page it had"
            ),
            Some(error @ "net::ERR_ABORTED") => bail!(
                "{url} opened no page ({error}: an empty answer, a download, or a kind of link \
                 this browser does not open); the tab still shows the one it had"
            ),
            Some(error) => match self.stopped_app_link().await {
                Some(why) => bail!("failed to navigate to {url}: {why}"),
                None => bail!("failed to navigate to {url}: {error}"),
            },
            None => {}
        }
        if answer["loaderId"].is_string() {
            self.forget_sensitive_nodes();
        } else {
            // It only moves within the document, and the answer comes before the new URL shows.
            let _ = tokio::time::timeout(Duration::from_secs(1), moved.next()).await;
        }
        Ok(None)
    }

    /// A new document has new nodes; ids from another renderer can collide.
    fn forget_sensitive_nodes(&self) {
        self.sensitive_nodes_guard()
            .remove(self.page.target_id().inner());
    }

    /// Navigates back in browser history. Without an earlier page it does nothing.
    pub async fn go_back(&self) -> Result<()> {
        let before = self.history_index().await?;
        if before == 0 {
            return Ok(());
        }
        self.eval("window.history.back()")
            .await
            .context("failed to navigate back")?;
        // No event says it is done: a page from the back/forward cache fires no `load`, and a route
        // within a page fires none at all. A page may also refuse to go.
        let arrived = async {
            while self.history_index().await.unwrap_or(before) == before {
                tokio::time::sleep(POLL).await;
            }
            while self
                .eval("document.readyState")
                .await
                .ok()
                .and_then(|state| state.into_value::<String>().ok())
                .is_none_or(|state| state != "complete")
            {
                tokio::time::sleep(POLL).await;
            }
            self.catch_up().await;
        };
        let _ = tokio::time::timeout(BACK_BUDGET, arrived).await;
        Ok(())
    }

    /// The page that going back leads to, if there is one.
    pub async fn previous_url(&self) -> Result<Option<String>> {
        let history = self.history().await?;
        let previous = usize::try_from(history.current_index - 1).ok();
        let previous = previous.and_then(|at| history.entries.get(at));
        Ok(previous.map(|entry| entry.url.clone()))
    }

    async fn history_index(&self) -> Result<i64> {
        Ok(self.history().await?.current_index)
    }

    async fn history(&self) -> Result<GetNavigationHistoryReturns> {
        let history = self.page.execute(GetNavigationHistoryParams::default());
        let history = history.await.context("failed to read the tab's history")?;
        Ok(history.result)
    }
}

#[cfg(test)]
mod tests {
    use super::require_full_url;

    #[test]
    fn a_url_without_a_scheme_is_refused_with_the_fix() {
        for url in [
            "",
            "example.com",
            "not a url",
            "//example.com/x",
            "example.com/?next=https://other.test",
            "localhost:3000/x",
            "127.0.0.1:3000/x",
            "example.com:443",
        ] {
            let error = require_full_url(url).expect_err(url).to_string();
            assert!(error.contains("start it with https://"), "{error}");
        }
        for url in [
            "https://example.com",
            "http://localhost:3000/x",
            "https://user:123@example.com",
            "about:blank",
            "data:text/html,1:2",
            "file:///tmp/a.html",
            "chrome://version",
        ] {
            require_full_url(url).expect(url);
        }
        for url in ["ftp://x/", "mailto:a@example.com", "SLACK://open"] {
            let error = require_full_url(url).expect_err(url).to_string();
            assert!(error.contains("open in another app"), "{error}");
        }
    }
}
