//! What Chrome reports by itself: tabs that come and go, dialogs, downloads.

use serde_json::{json, Value};

use crate::{
    cdp::Signal,
    downloads,
    host::{Host, State, Tab},
    tabs::is_blank,
    Failure,
};

const MAX_EVENTS: usize = 500;

impl Host {
    pub(crate) fn on_signal(&self, signal: Signal) {
        let Signal::Event {
            method,
            params,
            session,
        } = signal
        else {
            let mut state = self.state();
            // A connection already replaced is not this cell's loss.
            if state.cdp.as_ref().is_some_and(|cdp| cdp.is_closed()) {
                state.lost = true;
                state.synced = false;
            }
            return;
        };
        let mut state = self.state();
        let id = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let tab = session
            .as_ref()
            .and_then(|s| state.sessions.get(s).cloned());
        let mut keep = session.is_some();
        match method.as_str() {
            "Target.targetCreated" | "Target.targetInfoChanged" => {
                let info = params["targetInfo"].clone();
                let target = id(&info["targetId"]);
                let opener = state.tabs.get(&id(&info["openerId"])).map(|tab| tab.ours);
                if let (Some(ours), "Target.targetCreated", "page") =
                    (opener, method.as_str(), id(&info["type"]).as_str())
                {
                    // A popup belongs to its opener's owner, without becoming the current tab.
                    let popup = state.tabs.entry(target.clone()).or_default();
                    popup.ours |= ours;
                }
                state.targets.insert(target.clone(), info);
                self.visit(&mut state, &target);
            }
            "Target.targetDestroyed" => {
                let target = id(&params["targetId"]);
                state.drop_tab(&target);
                state.targets.remove(&target);
            }
            "Target.targetCrashed" => {
                let target = id(&params["targetId"]);
                if state.current.as_deref() == Some(target.as_str()) {
                    let url = state.url_of(&target).to_owned();
                    // It stays current: only a navigation or another tab leaves the crashed page.
                    state.gone = Some(format!(
                        "tab-crashed: your tab {target} {url} crashed. Nothing was sent. Call goto_url(url) to reload it or new_tab(url)."
                    ));
                }
            }
            "Target.attachedToTarget" => {
                if let Some(tab) = &tab {
                    // An iframe or worker of the tab, attached automatically.
                    state.sessions.insert(id(&params["sessionId"]), tab.clone());
                }
            }
            "Target.detachedFromTarget" => {
                let session = id(&params["sessionId"]);
                state.sessions.remove(&session);
                for tab in state.tabs.values_mut() {
                    if tab.session.as_ref() == Some(&session) {
                        // Attached again on the next command.
                        *tab = Tab {
                            ours: tab.ours,
                            ..Tab::default()
                        };
                    }
                }
            }
            "Page.javascriptDialogOpening" => {
                if let Some(tab) = tab.and_then(|tab| state.tabs.get_mut(&tab)) {
                    tab.dialog = Some(params.clone());
                    self.dialogs.send_replace(());
                }
            }
            "Page.javascriptDialogClosed" => {
                if let Some(tab) = tab.and_then(|tab| state.tabs.get_mut(&tab)) {
                    tab.dialog = None;
                }
            }
            "Page.frameNavigated" if params["frame"]["parentId"].is_null() => {
                state.navigated.extend(tab);
            }
            "Browser.downloadWillBegin" => {
                keep = true;
                let (guid, name) = (id(&params["guid"]), id(&params["suggestedFilename"]));
                state.started.push(name.clone());
                state.downloads.insert(guid, name);
            }
            "Browser.downloadProgress" => {
                keep = true;
                let guid = id(&params["guid"]);
                match params["state"].as_str() {
                    Some("completed") => {
                        if let Some(name) = state.downloads.remove(&guid) {
                            if let Err(error) = downloads::finish(&self.downloads_dir, &guid, &name)
                            {
                                tracing::warn!(%error, "a download keeps its temporary name");
                            }
                        }
                    }
                    Some("canceled") => drop(state.downloads.remove(&guid)),
                    _ => {}
                }
            }
            _ => {}
        }
        if keep {
            if state.events.len() == MAX_EVENTS {
                state.events.pop_front();
            }
            state
                .events
                .push_back(json!({ "method": method, "params": params, "session_id": session }));
        }
    }

    /// Notes the page a tab of ours shows, unless the policy hides that page.
    pub(crate) fn visit(&self, state: &mut State, tab: &str) {
        let url = state.url_of(tab).to_owned();
        let new = state.tabs.contains_key(tab) && !is_blank(&url) && !state.visited.contains(&url);
        if new && self.check(&url).is_ok() {
            state.visited.push(url);
        }
    }

    pub(crate) fn list_downloads(&self) -> Result<Value, Failure> {
        let unfinished: Vec<String> = self.state().downloads.keys().cloned().collect();
        let mut files: Vec<_> = std::fs::read_dir(&self.downloads_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|file| {
                let name = file.file_name().to_string_lossy().into_owned();
                let done = !name.ends_with(".crdownload") && !unfinished.contains(&name);
                Some((name, file.metadata().ok()?.len(), file.path())).filter(|_| done)
            })
            .collect();
        files.sort();
        Ok(files
            .into_iter()
            .map(|(name, size, path)| json!({ "name": name, "size": size, "path": path }))
            .collect())
    }
}
