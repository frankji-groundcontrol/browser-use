//! Sending a cell's DevTools commands: where each one goes, what the URL policy refuses, and what an
//! open dialog does to it.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use bu_actor::{leads_to_app, refuse_app_url};
use serde_json::{json, Value};

use crate::{
    cdp::Cdp,
    dialogs::ANSWER,
    host::{Host, OPTIONAL},
    policy::blocked,
    tabs::is_blank,
    Failure,
};

/// While a dialog is open: how long a page call may take before the dialog is blamed.
const DIALOG_PROBE: Duration = Duration::from_secs(2);
/// How long a tab may show nothing after a navigation we sent, before a call on it is refused.
const SETTLE: Duration = Duration::from_secs(2);
/// By then Chrome has a command whose answer nobody needs.
const SENT: Duration = Duration::from_millis(100);

impl Host {
    pub(crate) fn check(&self, url: &str) -> Result<(), Failure> {
        blocked(&self.actor.policy(), url).map_or(Ok(()), |why| Err(Failure::Blocked(why)))
    }

    /// For a URL about to be opened.
    pub(crate) fn check_new(&self, url: &str) -> Result<(), Failure> {
        self.check(url)?;
        refuse_app_url(url).map_err(|why| Failure::Runtime(why.to_string()))
    }

    /// Refuses to act on a tab that shows a disallowed page, however it got there.
    pub(crate) async fn guard(&self, cdp: &Cdp, tab: &str) -> Result<(), Failure> {
        if self.actor.policy().is_unrestricted() {
            return Ok(());
        }
        let session = self.session(cdp, tab).await?;
        match self.blocked_page(cdp, tab, &session).await? {
            Some(why) => Err(Failure::Blocked(self.reset(cdp, tab, why).await)),
            None => Ok(()),
        }
    }

    /// The result, unless the command ended up on a disallowed page.
    async fn unless_blocked(
        &self,
        cdp: &Cdp,
        tab: &str,
        result: Result<Value, Failure>,
    ) -> Result<Value, Failure> {
        let unanswered = matches!(&result, Err(Failure::Timeout(_) | Failure::Lost));
        if unanswered || self.actor.policy().is_unrestricted() {
            return result;
        }
        // Without one the tab is gone, which the next command is told.
        let session = self
            .state()
            .tabs
            .get(tab)
            .and_then(|tab| tab.session.clone());
        let Some(session) = session else {
            return result;
        };
        match self.blocked_page(cdp, tab, &session).await {
            Ok(Some(why)) => Err(Failure::Blocked(self.reset(cdp, tab, why).await)),
            _ => result,
        }
    }

    /// Why the policy forbids the page a tab shows. Waits for one that is on its way because of us.
    async fn blocked_page(
        &self,
        cdp: &Cdp,
        tab: &str,
        session: &str,
    ) -> Result<Option<String>, Failure> {
        let began = Instant::now();
        loop {
            let url = self.shown_url(cdp, tab, session).await?;
            // Nothing comes when it was refused.
            let refused = self
                .actor
                .nav_guard()
                .is_some_and(|guard| guard.refused(tab));
            let navigated = !refused && self.state().tabs.get(tab).is_some_and(|tab| tab.navigated);
            // A tab nobody sent anywhere, such as a popup its opener writes into, can stay without.
            if !url.is_empty() || !navigated {
                return Ok(blocked(&self.actor.policy(), &url));
            }
            if began.elapsed() > SETTLE {
                return Err(Failure::Timeout(format!(
                    "tab {tab} is still on its way to a page, which the URL policy has to see first. Nothing was sent. Call again."
                )));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The URL of the document that commands to the tab reach. Chrome answers `Page.navigate`
    /// before the browser's own record of the tab changes: for some milliseconds that is still
    /// empty, or names the page before. The page itself knows, unless a dialog froze it.
    async fn shown_url(&self, cdp: &Cdp, tab: &str, session: &str) -> Result<String, Failure> {
        if self.dialog_over(tab).is_none() {
            let tree = cdp
                .call(Some(session), "Page.getFrameTree", json!({}), OPTIONAL)
                .await;
            if let Ok(mut tree) = tree {
                let mut frame = tree["frameTree"]["frame"].take();
                // Chrome's error page stands for the URL that failed.
                for key in ["unreachableUrl", "url"] {
                    if let Value::String(url) = frame[key].take() {
                        return Ok(url);
                    }
                }
            }
        }
        let info = self.target_info(cdp, tab).await?;
        Ok(info["url"].as_str().unwrap_or_default().to_owned())
    }

    /// Navigates a tab off a disallowed page and says so. A tab that is not ours is left alone.
    async fn reset(&self, cdp: &Cdp, tab: &str, why: String) -> String {
        let short: String = tab.chars().take(8).collect();
        let held = self.state().tabs.get(tab).is_some_and(|tab| tab.ours);
        // A browser tool can have opened it, too.
        let guard = self.actor.nav_guard();
        let ours = self.own() || held || guard.is_some_and(|guard| guard.holds(tab));
        if !ours {
            return format!("{why}. Tab {short} shows it; browser-use did not open that tab and left it as it is");
        }
        let blank = async {
            self.state().tabs.entry(tab.to_owned()).or_default();
            let session = self.session(cdp, tab).await?;
            let params = json!({ "url": "about:blank" });
            let sent = cdp
                .call(Some(&session), "Page.navigate", params, OPTIONAL)
                .await?;
            // Or the other tools still judge the tab by the page it has just left.
            self.shown_frame(cdp, &session, &sent["loaderId"]).await;
            let mut state = self.state();
            if let Some(tab) = state.tabs.get_mut(tab) {
                tab.navigated = false;
            }
            state.navigated.insert(tab.to_owned());
            Ok::<_, Failure>(sent)
        };
        match blank.await {
            Ok(_) => format!(
                "{why}. Tab {short} showed it; browser-use navigated that tab to about:blank"
            ),
            Err(error) => {
                format!(
                    "{why}. Tab {tab} shows it and could not be reset ({}); close it",
                    error.text()
                )
            }
        }
    }

    pub(crate) async fn cdp(self: &Arc<Self>, request: &Value) -> Result<Value, Failure> {
        let method = request["method"].as_str().unwrap_or_default();
        let params = &request["params"];
        let timeout = Duration::try_from_secs_f64(request["timeout"].as_f64().unwrap_or(20.0))
            .map_err(|_| Failure::Runtime("the timeout must be a positive number".into()))?;
        if matches!(method, "Page.navigate" | "Target.createTarget") {
            self.check_new(params["url"].as_str().unwrap_or_default())?;
        }
        // None of these is a navigation of a tab, so the guard would not see them.
        if method == "Network.loadNetworkResource" {
            self.check(params["url"].as_str().unwrap_or_default())?;
        }
        if matches!(
            method,
            "Target.exposeDevToolsProtocol" | "Target.sendMessageToTarget"
        ) && !self.actor.policy().is_unrestricted()
        {
            return Err(Failure::Blocked(format!(
                "{method} is not available while domain rules are in force"
            )));
        }
        let cdp = self.link().await?;
        let session = request["session_id"].as_str();
        self.send(&cdp, session, method, params, timeout).await
    }

    async fn send(
        self: &Arc<Self>,
        cdp: &Cdp,
        session: Option<&str>,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        if method.starts_with("Target.") {
            return self.target_command(cdp, method, params, timeout).await;
        }
        // Also on `Page`. Chrome would go back to the user's own folder when this connection closes.
        if method.ends_with(".setDownloadBehavior") && self.own() {
            return Err(Failure::Runtime(format!(
                "{method} is not available: this server's browser saves every download to one directory, and each reply names the files that were saved."
            )));
        }
        if let Some(session) = session {
            let tab = {
                let state = self.state();
                let tab = state.sessions.get(session);
                tab.filter(|tab| state.tabs.contains_key(*tab)).cloned()
            };
            return match tab {
                Some(tab) => {
                    self.on_tab(cdp, &tab, session, method, params, timeout)
                        .await
                }
                None => {
                    cdp.call(Some(session), method, params.clone(), timeout)
                        .await
                }
            };
        }
        let tab = self.current(cdp).await?;
        let session = self.session(cdp, &tab).await?;
        let result = self
            .on_tab(cdp, &tab, &session, method, params, timeout)
            .await;
        let stale = matches!(&result, Err(Failure::Cdp(error)) if error.to_string().contains("Session with given id not found"));
        if !stale {
            return result;
        }
        // The same tab once more, never another one.
        if let Some(held) = self.state().tabs.get_mut(&tab) {
            held.session = None;
        }
        let session = self.session(cdp, &tab).await?;
        self.on_tab(cdp, &tab, &session, method, params, timeout)
            .await
    }

    /// `Target.*` commands always go to the browser, never through a tab's session.
    async fn target_command(
        &self,
        cdp: &Cdp,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let target = params["targetId"].as_str().unwrap_or_default();
        match method {
            "Target.getTargets" => Ok(json!({ "targetInfos": self.targets(cdp).await? })),
            "Target.attachToTarget" => {
                let info = self.target_info(cdp, target).await?;
                let page = info["type"] == "page";
                if page {
                    self.check(info["url"].as_str().unwrap_or_default())?;
                }
                let result = cdp.call(None, method, params.clone(), timeout).await?;
                let mut state = self.state();
                if let Some(session) = result["sessionId"].as_str() {
                    state.sessions.insert(session.to_owned(), target.to_owned());
                }
                if page {
                    state.tabs.entry(target.to_owned()).or_default();
                }
                Ok(result)
            }
            "Target.createTarget" => {
                let url = params["url"].as_str().unwrap_or_default();
                // Chrome does not hold the page of such a tab until it has our listener for links to
                // other apps. In somebody else's browser the tab is guarded only once it is there,
                // and its page can redirect.
                let blank_first =
                    !is_blank(url) && (self.own() || !self.actor.policy().is_unrestricted());
                let mut create = params.clone();
                if blank_first {
                    create["url"] = "about:blank".into();
                }
                let result = cdp.call(None, method, create, timeout).await?;
                let Some(tab) = result["targetId"].as_str() else {
                    return Ok(result);
                };
                self.actor.opened_tab(tab).await;
                {
                    let mut state = self.state();
                    let tab = state.tabs.entry(tab.to_owned()).or_default();
                    tab.ours = true;
                    tab.navigated = !is_blank(url);
                }
                if blank_first {
                    let session = self.session(cdp, tab).await?;
                    let to = json!({ "url": url });
                    // Chrome answers once the server has. Only a policy can refuse where that leads.
                    let wait = if self.actor.policy().is_unrestricted() {
                        timeout.min(SENT)
                    } else {
                        timeout
                    };
                    let opened = self.on_tab(cdp, tab, &session, "Page.navigate", &to, wait);
                    if let Err(refused @ Failure::Blocked(_)) = opened.await {
                        let close = json!({ "targetId": tab });
                        let _ = cdp.call(None, "Target.closeTarget", close, OPTIONAL).await;
                        self.state().drop_tab(tab);
                        return Err(refused);
                    }
                }
                Ok(result)
            }
            _ => cdp.call(None, method, params.clone(), timeout).await,
        }
    }

    /// One command on a tab we hold, under the URL policy.
    async fn on_tab(
        &self,
        cdp: &Cdp,
        tab: &str,
        session: &str,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let navigates = method == "Page.navigate";
        // Leaving a disallowed page is allowed; the new URL was checked before.
        if !navigates {
            self.guard(cdp, tab).await?;
        }
        let mut result = match method {
            ANSWER => self.answer_dialog(cdp, tab, session, params, timeout).await,
            _ => {
                self.unless_frozen(cdp, tab, session, method, params, timeout)
                    .await
            }
        };
        if navigates {
            if let Ok(done) = &mut result {
                self.name_app_link(cdp, session, done).await;
            }
            // Also without an answer: a page that takes long still comes. One that turned out to be
            // a download does not.
            let stays = matches!(&result, Ok(done) if done["errorText"] == "net::ERR_ABORTED");
            let blank = is_blank(params["url"].as_str().unwrap_or_default());
            let mut state = self.state();
            if let Some(tab) = state.tabs.get_mut(tab) {
                tab.navigated = !blank && !stays;
            }
            // The answer can come before the event that reports the new document.
            if result.is_ok() && !stays {
                state.navigated.insert(tab.to_owned());
            }
            drop(state);
            if let (Ok(done), Some(guard)) = (&result, self.actor.nav_guard().filter(|_| stays)) {
                if let Some(refusal) = guard.take(tab, done["loaderId"].as_str()) {
                    return Err(Failure::Blocked(refusal));
                }
            }
        }
        self.unless_blocked(cdp, tab, result).await
    }

    /// Chrome blames an administrator when a redirect led to another app, which this server stopped.
    async fn name_app_link(&self, cdp: &Cdp, session: &str, done: &mut Value) {
        if done["errorText"] != "net::ERR_BLOCKED_BY_ADMINISTRATOR" || !self.own() {
            return;
        }
        let frame = self.shown_frame(cdp, session, &done["loaderId"]).await;
        let link = frame["unreachableUrl"].as_str().unwrap_or_default();
        if refuse_app_url(link).is_err() {
            done["errorText"] = leads_to_app(link).into();
        }
    }

    /// The tab's frame once it shows the document that `Page.navigate` has announced: the answer
    /// comes a little before the document.
    async fn shown_frame(&self, cdp: &Cdp, session: &str, loader: &Value) -> Value {
        let began = Instant::now();
        while began.elapsed() < OPTIONAL {
            let mut tree = cdp
                .call(Some(session), "Page.getFrameTree", json!({}), OPTIONAL)
                .await
                .unwrap_or_default();
            let frame = tree["frameTree"]["frame"].take();
            if frame["loaderId"] == *loader {
                return frame;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Value::Null
    }

    /// An open dialog freezes the page, so a call it holds fails within seconds and names the
    /// dialog. The call stays queued: answering completes it.
    async fn unless_frozen(
        &self,
        cdp: &Cdp,
        tab: &str,
        session: &str,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let mut dialogs = self.dialogs.subscribe();
        let open = self.dialog_over(tab);
        let timeout = if open.is_some() {
            timeout.min(DIALOG_PROBE)
        } else {
            timeout
        };
        let call = cdp.call(Some(session), method, params.clone(), timeout);
        tokio::pin!(call);
        let result = loop {
            tokio::select! {
                biased;
                result = &mut call => break result,
                _ = dialogs.changed(), if open.is_none() => {}
                // Nobody signals the dialog of a tab the REPL has not attached to.
                () = tokio::time::sleep(DIALOG_PROBE), if open.is_none() => {}
            }
            if let Some(open) = self.dialog_over(tab) {
                return Err(self.held_by(tab, open, None));
            }
            // A crashed page never answers. Its tab stays the current one; a closed one does not.
            let mut state = self.state();
            if state.current.as_deref() == Some(tab) {
                if let Some(crash) = state.gone.take() {
                    let told = crash.replace("Nothing was sent.", "This command got no answer.");
                    return Err(Failure::Runtime(told));
                }
            }
        };
        match result {
            Err(Failure::Timeout(text)) => match open.or_else(|| self.dialog_over(tab)) {
                Some(open) => Err(self.held_by(tab, open, None)),
                None => Err(Failure::Timeout(text)),
            },
            Err(Failure::Cdp(error)) => match open {
                Some(open) => Err(self.held_by(tab, open, Some(error))),
                None => Err(Failure::Cdp(error)),
            },
            other => other,
        }
    }

    /// A page can still navigate itself to a disallowed site, by script or redirect: those tabs are
    /// reset once the cell is over.
    pub(crate) async fn sweep(&self, cdp: &Cdp) -> Vec<String> {
        let policy = self.actor.policy();
        if policy.is_unrestricted() {
            return Vec::new();
        }
        let Ok(all) = cdp
            .call(None, "Target.getTargets", json!({}), OPTIONAL)
            .await
        else {
            return Vec::new();
        };
        let mut notes = Vec::new();
        for info in all["targetInfos"].as_array().into_iter().flatten() {
            let (Some(tab), "page") = (
                info["targetId"].as_str(),
                info["type"].as_str().unwrap_or_default(),
            ) else {
                continue;
            };
            let mine = self.own() || {
                let state = self.state();
                let held = state.tabs.get(tab).is_some_and(|tab| tab.ours);
                held || state.current.as_deref() == Some(tab)
            };
            if !mine {
                continue;
            }
            let mut url = info["url"].as_str().unwrap_or_default().to_owned();
            if url.is_empty() {
                self.state().tabs.entry(tab.to_owned()).or_default();
                let Ok(session) = self.session(cdp, tab).await else {
                    continue;
                };
                url = self.shown_url(cdp, tab, &session).await.unwrap_or(url);
            }
            if let Some(why) = blocked(&policy, &url) {
                notes.push(format!("[{}]", self.reset(cdp, tab, why).await));
            }
        }
        notes
    }
}
