//! Sending a cell's DevTools commands: where each one goes, what the URL policy refuses, and what an
//! open dialog does to it.

use std::{sync::Arc, time::Duration};

use serde_json::{json, Value};

use crate::{
    cdp::Cdp,
    host::{Host, OPTIONAL},
    policy::blocked,
    Failure,
};

/// While a dialog is open: how long a page call may take before the dialog is blamed.
const DIALOG_PROBE: Duration = Duration::from_secs(2);

impl Host {
    pub(crate) fn check(&self, url: &str) -> Result<(), Failure> {
        blocked(&self.actor.policy(), url).map_or(Ok(()), |why| Err(Failure::Blocked(why)))
    }

    /// Refuses to act on a tab that shows a disallowed page, however it got there.
    pub(crate) async fn guard(&self, cdp: &Cdp, tab: &str) -> Result<(), Failure> {
        let policy = self.actor.policy();
        if policy.is_unrestricted() {
            return Ok(());
        }
        let info = self.target_info(cdp, tab).await?;
        match blocked(&policy, info["url"].as_str().unwrap_or_default()) {
            Some(why) => Err(Failure::Blocked(self.reset(cdp, tab, why).await)),
            None => Ok(()),
        }
    }

    /// Navigates a tab off a disallowed page and says so. A tab that is not ours is left alone.
    async fn reset(&self, cdp: &Cdp, tab: &str, why: String) -> String {
        let short: String = tab.chars().take(8).collect();
        let ours = self.own() || self.state().tabs.get(tab).is_some_and(|tab| tab.ours);
        if !ours {
            return format!("{why}. Tab {short} shows it; browser-use did not open that tab and left it as it is");
        }
        let blank = async {
            self.state().tabs.entry(tab.to_owned()).or_default();
            let session = self.session(cdp, tab).await?;
            let params = json!({ "url": "about:blank" });
            cdp.call(Some(&session), "Page.navigate", params, OPTIONAL)
                .await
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
            self.check(params["url"].as_str().unwrap_or_default())?;
        }
        let cdp = self.link().await?;
        let session = request["session_id"].as_str();
        // Before and after: another tool may read the page while the command changes it.
        self.actor.mark_page_changed();
        let result = self.send(&cdp, session, method, params, timeout).await;
        self.actor.mark_page_changed();
        if method == "Page.navigate" && result.is_ok() {
            // The answer can come before the event that reports the new document.
            let mut state = self.state();
            let tab = match session {
                Some(session) => state.sessions.get(session).cloned(),
                None => state.current.clone(),
            };
            state.navigated.extend(tab);
        }
        result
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
        // Leaving a disallowed page is allowed; its URL was checked above.
        let guarded = method != "Page.navigate";
        if let Some(session) = session {
            let tab = {
                let state = self.state();
                let tab = state.sessions.get(session);
                tab.filter(|tab| state.tabs.contains_key(*tab)).cloned()
            };
            if let Some(tab) = tab.filter(|_| guarded) {
                self.guard(cdp, &tab).await?;
            }
            return cdp
                .call(Some(session), method, params.clone(), timeout)
                .await;
        }
        let tab = self.current(cdp).await?;
        if guarded {
            self.guard(cdp, &tab).await?;
        }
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
                let result = cdp.call(None, method, params.clone(), timeout).await?;
                if let Some(tab) = result["targetId"].as_str() {
                    self.state().tabs.entry(tab.to_owned()).or_default().ours = true;
                    self.actor.opened_tab(tab);
                }
                Ok(result)
            }
            _ => cdp.call(None, method, params.clone(), timeout).await,
        }
    }

    /// One command on the current tab. An open dialog freezes the page, so a call it holds fails
    /// within seconds and names the dialog. The call stays queued: answering completes it.
    async fn on_tab(
        &self,
        cdp: &Cdp,
        tab: &str,
        session: &str,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let input = method.starts_with("Input.");
        let opens = input
            || matches!(
                method,
                "Runtime.evaluate"
                    | "Runtime.callFunctionOn"
                    | "Runtime.awaitPromise"
                    | "Page.navigate"
                    | "Page.reload"
            );
        if !opens && method != "Page.captureScreenshot" {
            return cdp
                .call(Some(session), method, params.clone(), timeout)
                .await;
        }
        let mut dialogs = self.dialogs.subscribe();
        let open = self.state().dialog(tab);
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
                _ = dialogs.changed(), if opens && open.is_none() => {
                    if let Some(dialog) = self.state().dialog(tab) {
                        return Err(Failure::Dialog { dialog, cause: None });
                    }
                }
            }
        };
        match result {
            Err(Failure::Timeout(text)) => match open.or_else(|| self.state().dialog(tab)) {
                Some(dialog) => Err(Failure::Dialog {
                    dialog,
                    cause: None,
                }),
                None => Err(Failure::Timeout(text)),
            },
            Err(Failure::Cdp(error)) => match open {
                Some(dialog) => Err(Failure::Dialog {
                    dialog,
                    cause: Some(error),
                }),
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
            if let Some(why) = blocked(&policy, info["url"].as_str().unwrap_or_default()) {
                if mine {
                    notes.push(format!("[{}]", self.reset(cdp, tab, why).await));
                }
            }
        }
        notes
    }
}
