//! Opening pages and going back.

use std::{
    borrow::Cow,
    collections::HashMap,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use chromiumoxide::{
    cdp::browser_protocol::{
        network::{EventLoadingFailed, EventRequestWillBeSent, RequestId, ResourceType},
        page::{
            EventFrameNavigated, EventNavigatedWithinDocument, GetFrameTreeParams,
            GetNavigationHistoryParams, GetNavigationHistoryReturns, NavigateToHistoryEntryParams,
            StopLoadingParams,
        },
    },
    listeners::EventStream,
    page::Page,
    Command, Method,
};
use futures_util::{FutureExt, StreamExt};
use serde::Serialize;
use serde_json::Value;
use url::{ParseError, Url};

use crate::{closed_tab::has_closed, BrowserPage};

/// Upstream's budgets: for a page to arrive, and then for it to load.
const COMMIT_BUDGET: Duration = Duration::from_secs(20);
const READINESS_BUDGET: Duration = Duration::from_secs(8);
/// How long the answer to a navigation may come after the page is complete.
const LATE_LOAD: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(20);
/// Chrome's word for a navigation that ended without a page.
const ABORTED: &str = "net::ERR_ABORTED";

fn sent_no_page(url: &str) -> String {
    format!(
        "{url} sent no page within {}s; the tab still shows the one it had",
        COMMIT_BUDGET.as_secs()
    )
}

fn opened_no_page(url: &str) -> String {
    format!(
        "{url} opened no page ({ABORTED}: an empty answer, a download, or a kind of link this \
         browser does not open); the tab still shows the one it had"
    )
}

fn still_loading() -> String {
    format!(
        "page did not finish loading within {}s; the DOM is committed and usable but some subresources are still pending",
        READINESS_BUDGET.as_secs()
    )
}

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
        let committed = committed(self.page.event_listener().await?);
        let mut moved = self
            .page
            .event_listener::<EventNavigatedWithinDocument>()
            .await?;
        // Resolves at the `load` event, or at once when no document follows.
        let loaded = self.page.execute(Navigate { url });
        tokio::pin!(loaded);
        let answer = tokio::select! {
            answer = &mut loaded => answer,
            _ = committed => {
                // A page whose script goes elsewhere in vain is complete without a `load` event.
                let complete = async {
                    let complete = self.complete(url).await;
                    tokio::time::sleep(LATE_LOAD).await;
                    complete
                };
                tokio::select! {
                    answer = &mut loaded => answer,
                    complete = complete => {
                        self.forget_sensitive_nodes();
                        return complete.map(|()| None);
                    }
                    () = tokio::time::sleep(READINESS_BUDGET) => {
                        self.forget_sensitive_nodes();
                        let _ = self.page.execute(StopLoadingParams::default()).await;
                        return Ok(Some(still_loading()));
                    }
                }
            }
            () = tokio::time::sleep(COMMIT_BUDGET) => {
                // Or a late answer would replace whatever the caller does next.
                let _ = self.page.execute(StopLoadingParams::default()).await;
                bail!(sent_no_page(url))
            }
        };
        let answer = answer
            .with_context(|| format!("failed to navigate to {url}"))?
            .result;
        if answer["errorText"] == ABORTED {
            let tab = self.page.target_id().inner();
            if let Some(refusal) = self.guard.take(tab, answer["loaderId"].as_str()) {
                bail!("navigation blocked by security policy: {refusal}");
            }
        }
        match answer["errorText"].as_str() {
            Some(ABORTED) if answer["isDownload"] == true => bail!(
                "{url} is a file, not a page: its download has started, and the tab still shows \
                 the page it had"
            ),
            Some(ABORTED) => bail!(opened_no_page(url)),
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

    /// Navigates back in browser history. Returns what [`Self::navigate`] does, and an error as well
    /// when there is no earlier page or the URL policy refused where it led.
    pub async fn go_back(&self) -> Result<Option<String>> {
        let history = self.history().await?;
        let before = history.current_index;
        let entry = |at: i64| history.entries.get(usize::try_from(at).ok()?);
        let Some(target) = entry(before - 1) else {
            bail!("this tab has no earlier page");
        };
        let previous = target.url.as_str();
        // Then it can be a frame that goes back, of which the page's own events do not tell.
        let same_url = entry(before).is_some_and(|entry| entry.url == previous);
        let committed = committed(self.page.event_listener().await?);
        let mut moved = self
            .page
            .event_listener::<EventNavigatedWithinDocument>()
            .await?;
        let mut requests = PageRequests::of(&self.page).await?;
        let tab = self.page.target_id().inner();
        let began = Instant::now();
        // Not `history.back()`, which a page cannot run while it waits for another one, and which a
        // blank page interrupts by taking its place at once.
        self.page
            .execute(NavigateToHistoryEntryParams::new(target.id))
            .await
            .context("failed to navigate back")?;
        // Not `load`, which a page from the back/forward cache does not fire. Chrome names the entry
        // it is still on its way to as the current one. A page may also refuse to go.
        let arrived = async {
            tokio::pin!(committed);
            let mut went_back = false;
            loop {
                tokio::select! {
                    error_page = &mut committed => return Ok(Some(error_page)),
                    event = moved.next() => {
                        if event.context("the tab has closed")?.frame_id.inner() == tab {
                            return Ok(None);
                        }
                    }
                    () = tokio::time::sleep(POLL) => {}
                }
                requests.update(tab);
                if let Some(refusal) = self.guard.take_since(tab, began) {
                    bail!("navigation blocked by security policy: {refusal}");
                }
                if requests.failure() == Some(ABORTED) {
                    bail!(opened_no_page(previous));
                }
                if went_back && requests.last.is_none() {
                    return Ok(None);
                }
                went_back = same_url && self.history_index().await.unwrap_or(before) != before;
            }
        };
        let Ok(arrived) = tokio::time::timeout(COMMIT_BUDGET, arrived).await else {
            // Until it ends, the tab answers no script.
            let _ = self.page.execute(StopLoadingParams::default()).await;
            bail!(sent_no_page(previous));
        };
        let Some(error_page) = arrived? else {
            return Ok(None);
        };
        if error_page {
            let app_link = self.stopped_app_link().await;
            tokio::time::sleep(POLL).await;
            requests.update(tab);
            let why = app_link.as_deref().or_else(|| requests.failure());
            let why = why.unwrap_or("Chrome shows an error page");
            bail!("failed to navigate to {previous}: {why}");
        }
        let loaded = self.complete(previous);
        let Ok(loaded) = tokio::time::timeout(READINESS_BUDGET, loaded).await else {
            let _ = self.page.execute(StopLoadingParams::default()).await;
            return Ok(Some(still_loading()));
        };
        loaded?;
        self.catch_up().await;
        Ok(None)
    }

    /// Waits until the document has loaded.
    async fn complete(&self, url: &str) -> Result<()> {
        // A page that is closing its tab stops loading, and then counts as complete.
        let ready = "document.readyState === 'complete' && window.closed !== true";
        loop {
            match self.eval(ready).await {
                Err(error) if has_closed(&error) => {
                    bail!("failed to navigate to {url}: the tab has closed")
                }
                Ok(ready) if ready.value() == Some(&true.into()) => return Ok(()),
                _ => tokio::time::sleep(POLL).await,
            }
        }
    }

    /// The page the tab shows and the one that going back leads to, also while a page that waits for
    /// another one answers no script.
    pub async fn history_urls(&self) -> Result<[Option<String>; 2]> {
        let history = self.history().await?;
        let url = |at: i64| {
            let entry = history.entries.get(usize::try_from(at).ok()?);
            entry.map(|entry| entry.url.clone())
        };
        Ok([url(history.current_index), url(history.current_index - 1)])
    }

    /// The URL that failed, when the tab shows Chrome's error page.
    pub(crate) async fn failed_url(&self) -> Option<String> {
        let tree = self.page.execute(GetFrameTreeParams::default());
        tree.await.ok()?.result.frame_tree.frame.unreachable_url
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

/// Waits for the tab's next document. Whether it is Chrome's error page.
async fn committed(mut navigated: EventStream<EventFrameNavigated>) -> bool {
    while let Some(event) = navigated.next().await {
        if event.frame.parent_id.is_none() {
            return event.frame.unreachable_url.is_some();
        }
    }
    std::future::pending().await
}

/// What a tab asks servers for, to know what became of a page that never came.
struct PageRequests {
    sent: EventStream<EventRequestWillBeSent>,
    failed: EventStream<EventLoadingFailed>,
    /// The last one for the page itself. Chrome sends none for a page it has kept.
    last: Option<RequestId>,
    failures: HashMap<RequestId, String>,
}

impl PageRequests {
    async fn of(page: &Page) -> Result<Self> {
        Ok(Self {
            sent: page.event_listener().await?,
            failed: page.event_listener().await?,
            last: None,
            failures: HashMap::new(),
        })
    }

    /// Takes in what has happened by now.
    fn update(&mut self, tab: &str) {
        while let Some(Some(event)) = self.sent.next().now_or_never() {
            let frame = event.frame_id.as_ref().map(|frame| frame.inner().as_str());
            if event.r#type == Some(ResourceType::Document) && frame == Some(tab) {
                self.last = Some(event.request_id.clone());
            }
        }
        while let Some(Some(event)) = self.failed.next().now_or_never() {
            let id = event.request_id.clone();
            self.failures.insert(id, event.error_text.clone());
        }
    }

    /// Why there will be no page, once that is certain.
    fn failure(&self) -> Option<&str> {
        let failure = self.failures.get(self.last.as_ref()?);
        failure.map(String::as_str)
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
