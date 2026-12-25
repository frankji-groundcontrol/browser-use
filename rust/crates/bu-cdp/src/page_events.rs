//! What pages report on their own: JavaScript dialogs and failed document loads.
//!
//! An open dialog freezes its page, every page that shares its renderer, and each
//! CDP call on them, so a background task answers it as soon as it opens.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use chromiumoxide::{
    browser::Browser,
    cdp::browser_protocol::{
        page::HandleJavaScriptDialogParams,
        target::{EventReceivedMessageFromTarget, EventTargetCreated, SessionId},
    },
};
use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::watch;

/// Longest dialog message reported, in characters.
const MAX_DIALOG_CHARS: usize = 300;

type SharedBrowser = tokio::sync::Mutex<Browser>;

/// Shared by a session, its page handles, and its background task.
#[derive(Debug, Clone)]
pub(crate) struct PageEvents(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    /// Lines for the next tool result, oldest first.
    notices: Mutex<Vec<String>>,
    /// Network error of each page's last failed document load, by target id.
    load_errors: Mutex<HashMap<String, String>>,
    /// Target ids whose dialogs are ours to answer; `None` means every page.
    ours: Option<Mutex<HashSet<String>>>,
    accept_dialogs: watch::Sender<bool>,
    /// Every open dialog, by target id, with the session that heard of it and so can answer it.
    dialogs: Mutex<HashMap<String, (SessionId, Value)>>,
}

impl PageEvents {
    /// `all_pages` is for a browser nobody else uses. Otherwise only the pages named
    /// with [`Self::add_page`], and popups they open, have their dialogs answered.
    pub(crate) fn new(all_pages: bool) -> Self {
        Self(Arc::new(Shared {
            notices: Mutex::default(),
            load_errors: Mutex::default(),
            ours: (!all_pages).then(Mutex::default),
            accept_dialogs: watch::Sender::new(true),
            dialogs: Mutex::default(),
        }))
    }

    pub(crate) fn add_page(&self, target_id: &str) {
        if let Some(ours) = &self.0.ours {
            lock(ours).insert(target_id.to_owned());
        }
    }

    fn is_ours(&self, target_id: &str) -> bool {
        match &self.0.ours {
            Some(ours) => lock(ours).contains(target_id),
            None => true,
        }
    }

    pub(crate) fn note(&self, line: String) {
        lock(&self.0.notices).push(line);
    }

    pub(crate) fn take_notices(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.0.notices))
    }

    /// Off leaves dialogs open for someone else to answer. Turning it back on
    /// accepts one that is still open.
    pub(crate) fn accept_dialogs(&self, on: bool) {
        self.0.accept_dialogs.send_replace(on);
    }

    /// The network error behind Chrome's error page, when `document_url` is that page.
    pub(crate) fn load_error(&self, target_id: &str, document_url: &str) -> Option<String> {
        document_url
            .starts_with("chrome-error:")
            .then(|| lock(&self.0.load_errors).get(target_id).cloned())
            .flatten()
    }

    /// Runs until the connection ends. Holds the browser weakly, so that dropping
    /// the session still ends its process.
    pub(crate) async fn listen(self, browser: Weak<SharedBrowser>) {
        let streams = async {
            let owner = browser.upgrade()?;
            let owner = owner.lock().await;
            let created = owner.event_listener::<EventTargetCreated>().await;
            let messages = owner.event_listener::<EventReceivedMessageFromTarget>();
            Some((created.ok()?, messages.await.ok()?))
        };
        let Some((mut created, mut messages)) = streams.await else {
            return;
        };

        let mut accepting = self.0.accept_dialogs.subscribe();
        let mut open: HashMap<SessionId, Value> = HashMap::new();
        loop {
            tokio::select! {
                // A popup is known before it can raise a dialog.
                biased;
                Some(event) = created.next() => {
                    let target = &event.target_info;
                    if target.opener_id.as_ref().is_some_and(|id| self.is_ours(id.inner())) {
                        self.add_page(target.target_id.inner());
                    }
                }
                message = messages.next() => {
                    let Some(message) = message else {
                        return;
                    };
                    self.on_message(&message, &mut open);
                }
                Ok(()) = accepting.changed() => {}
            }
            if *accepting.borrow_and_update() {
                for (session_id, dialog) in open.drain() {
                    let line = dialog_line(&dialog);
                    // Noted before the answer: the call it held returns right after.
                    self.note(line.clone());
                    let (events, browser) = (self.clone(), browser.clone());
                    tokio::spawn(async move {
                        let text = dialog["defaultPrompt"].as_str().unwrap_or_default();
                        if !answer(browser, session_id, true, Some(text.to_owned())).await {
                            // Someone else answered it first.
                            lock(&events.0.notices).retain(|note| *note != line);
                        }
                    });
                }
            }
        }
    }

    fn on_message(
        &self,
        event: &EventReceivedMessageFromTarget,
        open: &mut HashMap<SessionId, Value>,
    ) {
        let mut message: Value = serde_json::from_str(&event.message).unwrap_or_default();
        let target_id = message["targetId"].as_str().unwrap_or_default().to_owned();
        let params = message["params"].take();
        if message["method"] == "Page.javascriptDialogOpening" {
            let known = (event.session_id.clone(), params.clone());
            lock(&self.0.dialogs).insert(target_id.clone(), known);
        }
        match message["method"].as_str() {
            Some("Page.javascriptDialogOpening") if self.is_ours(&target_id) => {
                open.insert(event.session_id.clone(), params);
            }
            Some("Page.javascriptDialogClosed") => {
                open.remove(&event.session_id);
                lock(&self.0.dialogs).remove(&target_id);
            }
            Some("Network.loadingFailed")
                if params["type"] == "Document" && params["canceled"] != true =>
            {
                let error = params["errorText"].as_str().unwrap_or_default();
                lock(&self.0.load_errors).insert(target_id, error.to_owned());
            }
            _ => {}
        }
    }
}

async fn answer(
    browser: Weak<SharedBrowser>,
    session_id: SessionId,
    accept: bool,
    prompt_text: Option<String>,
) -> bool {
    let Some(browser) = browser.upgrade() else {
        return false;
    };
    let answer = HandleJavaScriptDialogParams {
        accept,
        prompt_text,
    };
    let sent = async {
        let browser = browser.lock().await;
        browser.execute_on_session(session_id, answer).await
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(5), sent).await,
        Ok(Ok(_))
    )
}

fn dialog_line(dialog: &Value) -> String {
    let kind = dialog["type"].as_str().unwrap_or("dialog");
    let message = dialog["message"].as_str().unwrap_or_default();
    let mut shown: String = message.chars().take(MAX_DIALOG_CHARS).collect();
    if message.chars().nth(MAX_DIALOG_CHARS).is_some() {
        shown.push('…');
    }
    format!("[dialog {kind}] {} (accepted)", Value::from(shown))
}

/// A session's JavaScript dialogs, and whether it answers them itself. Usable while a page is frozen.
#[derive(Debug, Clone)]
pub struct DialogSwitch {
    pub(crate) events: PageEvents,
    pub(crate) browser: Weak<SharedBrowser>,
}

impl DialogSwitch {
    /// Off leaves dialogs open for someone else to answer; on accepts one still open.
    pub fn accept(&self, on: bool) {
        self.events.accept_dialogs(on);
    }

    /// The dialogs open now, by the target id of their page: what `Page.javascriptDialogOpening`
    /// said of each.
    pub fn open(&self) -> HashMap<String, Value> {
        let dialogs = lock(&self.events.0.dialogs);
        dialogs
            .iter()
            .map(|(id, (_, dialog))| (id.clone(), dialog.clone()))
            .collect()
    }

    /// Answers the dialog of a page for a client that attached after it opened, which cannot.
    /// False when there is none.
    pub async fn answer(&self, target_id: &str, accept: bool, prompt_text: Option<String>) -> bool {
        let dialog = lock(&self.events.0.dialogs).remove(target_id);
        match dialog {
            Some((session, _)) => answer(self.browser.clone(), session, accept, prompt_text).await,
            None => false,
        }
    }
}

/// A poisoned list is still a valid list.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dialog_lines_are_quoted_and_clipped() {
        assert_eq!(
            dialog_line(&json!({"type": "confirm", "message": "Delete \"a\"?\nSure?"})),
            r#"[dialog confirm] "Delete \"a\"?\nSure?" (accepted)"#
        );
        let line = dialog_line(&json!({"type": "alert", "message": "é".repeat(301)}));
        assert!(line.contains(&format!("{}…\"", "é".repeat(300))));
    }

    #[test]
    fn only_our_pages_are_answered_in_someone_elses_browser() {
        let events = PageEvents::new(false);
        events.add_page("ours");
        assert!(events.is_ours("ours") && !events.is_ours("theirs"));
        assert!(PageEvents::new(true).is_ours("any"));
    }
}
