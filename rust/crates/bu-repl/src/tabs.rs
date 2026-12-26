//! The tabs cells drive: which one is current, and opening, switching and closing them.

use std::sync::Arc;

use bu_actor::BrowserKind;
use serde_json::{json, Value};

use crate::{
    cdp::Cdp,
    host::{Host, State, OPTIONAL, STANDARD},
    policy::blocked,
    Failure,
};

impl Host {
    pub(crate) async fn target_info(&self, cdp: &Cdp, target: &str) -> Result<Value, Failure> {
        let mut info = cdp
            .call(
                None,
                "Target.getTargetInfo",
                json!({ "targetId": target }),
                STANDARD,
            )
            .await?;
        Ok(info["targetInfo"].take())
    }

    /// The tab commands without a session go to. Raises once when the last one closed.
    pub(crate) async fn current(&self, cdp: &Cdp) -> Result<String, Failure> {
        let _one = self.choosing.lock().await;
        {
            let mut state = self.state();
            if let Some(gone) = state.gone.take() {
                return Err(Failure::Runtime(gone));
            }
            if let Some(tab) = &state.current {
                return Ok(tab.clone());
            }
        }
        self.open(cdp).await
    }

    /// Whether the browser is one of ours. Not while it is unknown: a sweep can still be at work when
    /// `browser_close_all` forgets the browser, and it must not touch the tabs of a person.
    pub(crate) fn own(&self) -> bool {
        let kind = self.state().kind;
        kind.is_some_and(|kind| kind != BrowserKind::Attached)
    }

    /// A blank tab of our own, made current. Visible only in our own browser: there a hidden tab
    /// never paints, which stalls scrolling and drops keys, and nobody else is looking.
    async fn open(&self, cdp: &Cdp) -> Result<String, Failure> {
        let params = json!({ "url": "about:blank", "background": true });
        let created = cdp
            .call(None, "Target.createTarget", params, STANDARD)
            .await?;
        let tab = created["targetId"].as_str().unwrap_or_default().to_owned();
        self.state().tabs.entry(tab.clone()).or_default().ours = true;
        self.actor.opened_tab(&tab).await;
        self.switch(cdp, &tab, self.own()).await?;
        self.tell_actor().await;
        Ok(tab)
    }

    /// The REPL's session on a tab it holds, attached on first use.
    pub(crate) async fn session(&self, cdp: &Cdp, tab: &str) -> Result<String, Failure> {
        let _one = self.attaching.lock().await;
        let held = |state: &State| state.tabs.get(tab).map(|tab| tab.session.clone());
        match held(&self.state()) {
            Some(Some(session)) => return Ok(session),
            Some(None) => {}
            None => return Err(self.take_gone()),
        }
        let patience = self.patience(tab);
        let params = json!({ "targetId": tab, "flatten": true });
        let attached = cdp
            .call(None, "Target.attachToTarget", params, STANDARD)
            .await;
        if matches!(&attached, Err(Failure::Cdp(error)) if error.to_string().contains("No target with given id"))
        {
            self.state().drop_tab(tab);
            return Err(self.take_gone());
        }
        let session = attached?["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let focus = {
            let mut state = self.state();
            let Some(held) = state.tabs.get_mut(tab) else {
                drop(state);
                return Err(self.take_gone());
            };
            held.session = Some(session.clone());
            state.sessions.insert(session.clone(), tab.to_owned());
            state.focus_emulation
        };
        // Not to service workers: while this session is attached a new one never starts. The first
        // two are what Chrome leaves out by itself.
        let exclude = |kind: &str| json!({ "type": kind, "exclude": true });
        let auto_attach = json!({
            "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true,
            "filter": [exclude("browser"), exclude("tab"), exclude("service_worker"), {}],
        });
        let enable = [
            Some(("Page.enable", json!({}))),
            Some(("DOM.enable", json!({}))),
            Some(("Runtime.enable", json!({}))),
            Some(("Network.enable", json!({}))),
            Some(("Target.setAutoAttach", auto_attach)),
            focus.then(|| {
                (
                    "Emulation.setFocusEmulationEnabled",
                    json!({ "enabled": true }),
                )
            }),
        ];
        futures_util::future::join_all(enable.into_iter().flatten().map(|(method, params)| {
            let session = &session;
            async move {
                let done = cdp.call(Some(session), method, params, patience).await;
                if let (Err(error), false) = (done, patience.is_zero()) {
                    tracing::warn!(?error, method, "tab setup step failed");
                }
            }
        }))
        .await;
        // One that opened before `Page.enable` is news to this session. After the steps above, so
        // that none falls in between.
        let earlier = self.actor.open_dialogs().remove(tab);
        if let Some(held) = self.state().tabs.get_mut(tab) {
            held.dialog = held.dialog.take().or(earlier);
        }
        Ok(session)
    }

    fn take_gone(&self) -> Failure {
        let gone = self.state().gone.take();
        Failure::Runtime(gone.unwrap_or_else(|| {
            "tab-closed: that tab was closed. Nothing was sent. Call list_tabs().".into()
        }))
    }

    /// Makes a held tab current. Only the current tab reports Network events, so a busy background
    /// tab cannot push them out of the buffer.
    pub(crate) async fn switch(
        &self,
        cdp: &Cdp,
        tab: &str,
        activate: bool,
    ) -> Result<String, Failure> {
        let (left, old, attached) = {
            let state = self.state();
            let session = |id: &str| state.tabs.get(id).and_then(|tab| tab.session.clone());
            let left = state.current.clone().filter(|current| current != tab);
            let old = left.as_deref().and_then(session);
            (left.unwrap_or_default(), old, session(tab).is_some())
        };
        let session = self.session(cdp, tab).await?;
        let network = |method, tab: &str, session: Option<String>| {
            let patience = self.patience(tab);
            async move {
                if let Some(session) = session {
                    let _ = cdp.call(Some(&session), method, json!({}), patience).await;
                }
            }
        };
        let again = (attached && old.is_some()).then(|| session.clone());
        tokio::join!(
            network("Network.disable", &left, old),
            network("Network.enable", tab, again)
        );
        {
            let mut state = self.state();
            state.current = Some(tab.to_owned());
            state.gone = None;
            state.orphaned = false;
            self.visit(&mut state, tab);
        }
        if activate {
            let params = json!({ "targetId": tab });
            let _ = cdp
                .call(None, "Target.activateTarget", params, OPTIONAL)
                .await;
        }
        Ok(session)
    }

    pub(crate) async fn new_tab(self: &Arc<Self>, url: &str) -> Result<Value, Failure> {
        self.check_new(url)?;
        let cdp = self.link().await?;
        let _one = self.choosing.lock().await;
        let guard = self.actor.nav_guard();
        let reuse = {
            let mut state = self.state();
            state.gone = None;
            let current = state.current.clone();
            // Chrome reports a new URL some milliseconds after it answered the navigation.
            let sent = |tab: &String| state.tabs.get(tab).is_some_and(|tab| tab.navigated);
            // Not a tab of the user: the URL policy cannot hold its pages.
            let held = |tab: &String| guard.is_some_and(|guard| guard.holds(tab));
            current
                .filter(|tab| url != "about:blank" && is_blank(state.url_of(tab)) && !sent(tab))
                .filter(held)
        };
        let tab = match reuse {
            Some(tab) => {
                self.switch(&cdp, &tab, self.own()).await?;
                tab
            }
            None => self.open(&cdp).await?,
        };
        Ok(tab.into())
    }

    pub(crate) async fn switch_tab(
        self: &Arc<Self>,
        target: Option<&str>,
        url: Option<&str>,
        activate: Option<bool>,
    ) -> Result<Value, Failure> {
        let cdp = self.link().await?;
        let target = target.unwrap_or_default();
        let Ok(info) = self.target_info(&cdp, target).await else {
            return Err(Failure::Runtime(format!(
                "tab-closed: tab {target} does not exist. Nothing was sent. Call list_tabs()."
            )));
        };
        let shown = info["url"].as_str().unwrap_or_default();
        let held = self.state().tabs.contains_key(target);
        self.check(shown)?;
        if let Some(url) = url.filter(|url| !held && !url.is_empty() && *url != shown) {
            return Err(Failure::Runtime(format!(
                "tab-changed: tab {target} now shows {shown}, not {url}. Nothing was sent. Call list_tabs() and pick again."
            )));
        }
        let _one = self.choosing.lock().await;
        self.state().tabs.entry(target.to_owned()).or_default();
        let activate = activate.unwrap_or_else(|| self.own());
        let session = self.switch(&cdp, target, activate).await?;
        self.tell_actor().await;
        Ok(session.into())
    }

    pub(crate) async fn close_tab(
        self: &Arc<Self>,
        target: Option<&str>,
    ) -> Result<Value, Failure> {
        let cdp = self.link().await?;
        let tab = {
            let state = self.state();
            let Some(tab) = target.map(str::to_owned).or_else(|| state.current.clone()) else {
                return Err(Failure::Runtime(
                    "close_tab: you have no current tab. Call list_tabs().".into(),
                ));
            };
            if !state.tabs.contains_key(&tab) {
                return Err(Failure::Runtime(format!(
                    "tab {tab} is not yours; switch_tab() to it first"
                )));
            }
            tab
        };
        let params = json!({ "targetId": tab });
        cdp.call(None, "Target.closeTarget", params, STANDARD)
            .await?;
        self.state().drop_tab(&tab);
        self.tell_actor().await;
        Ok(tab.into())
    }

    pub(crate) async fn list_tabs(self: &Arc<Self>) -> Result<Value, Failure> {
        let cdp = self.link().await?;
        let targets = self.targets(&cdp).await?;
        let state = self.state();
        Ok(targets
            .iter()
            .filter(|info| info["type"] == "page")
            .map(|info| {
                let id = info["targetId"].as_str().unwrap_or_default();
                let owner = state.tabs.contains_key(id).then_some("you");
                json!({ "targetId": id, "target_id": id, "owner": owner, "title": info["title"], "url": info["url"] })
            })
            .collect())
    }

    /// Every target the policy lets the model know about: a disallowed tab's URL and title stay
    /// hidden, as in `browser_list_tabs`.
    pub(crate) async fn targets(&self, cdp: &Cdp) -> Result<Vec<Value>, Failure> {
        let mut all = cdp
            .call(None, "Target.getTargets", json!({}), STANDARD)
            .await?;
        let policy = self.actor.policy();
        let Value::Array(mut infos) = all["targetInfos"].take() else {
            return Ok(Vec::new());
        };
        infos.retain(|info| {
            let url = info["url"].as_str().unwrap_or_default();
            info["type"] != "page" || blocked(&policy, url).is_none()
        });
        Ok(infos)
    }

    /// The first out-of-process iframe inside the current tab whose URL contains `part`.
    pub(crate) async fn iframe_target(self: &Arc<Self>, part: &str) -> Result<Value, Failure> {
        let cdp = self.link().await?;
        let tab = self.current(&cdp).await?;
        let session = self.session(&cdp, &tab).await?;
        let targets = self.targets(&cdp).await?;
        for info in &targets {
            let (Some(id), Some(url)) = (info["targetId"].as_str(), info["url"].as_str()) else {
                continue;
            };
            if info["type"] != "iframe" || !url.contains(part) {
                continue;
            }
            // Up to the outermost known frame: its tab, when Chrome reports every parent.
            let mut root = id;
            for _ in 0..16 {
                let known = targets.iter().find(|info| info["targetId"] == root);
                match known.and_then(|info| info["parentFrameId"].as_str()) {
                    Some(parent) => root = parent,
                    None => break,
                }
            }
            let is_tab = targets
                .iter()
                .any(|info| info["targetId"] == root && info["type"] == "page");
            // Otherwise the tab can still vouch for a frame one of its elements owns.
            let inside = if is_tab {
                root == tab
            } else {
                let params = json!({ "frameId": id });
                cdp.call(Some(&session), "DOM.getFrameOwner", params, STANDARD)
                    .await
                    .is_ok()
            };
            if inside {
                return Ok(id.into());
            }
        }
        Ok(Value::Null)
    }
}

pub(crate) fn is_blank(url: &str) -> bool {
    matches!(url, "" | "about:blank" | "data:text/html,")
        || [
            "about:blank#",
            "chrome://newtab",
            "chrome://new-tab-page",
            "edge://newtab",
            "about:newtab",
        ]
        .iter()
        .any(|prefix| url.starts_with(prefix))
}
