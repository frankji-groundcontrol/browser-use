//! What pages report on their own: JavaScript dialogs and failed document loads.
//!
//! An open dialog freezes its page, every page that shares its renderer, and each
//! CDP call on them, so a background task answers it as soon as it opens.

use std::{
    collections::{HashMap, HashSet, VecDeque},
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

use crate::app_links::AppLinks;

/// Longest dialog message reported, in characters.
const MAX_DIALOG_CHARS: usize = 300;
/// A page can raise dialogs on a timer for hours before anyone reads about them.
const MAX_NOTICES: usize = 20;

/// Read by everything but closing it: a call that waits for one page must not hold up the answer that
/// another page waits for.
pub(crate) type SharedBrowser = tokio::sync::RwLock<Browser>;

/// Shared by a session, its page handles, and its background task.
#[derive(Debug, Clone)]
pub(crate) struct PageEvents(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    notices: Mutex<Notices>,
    /// Network error of each page's last failed document load, by target id.
    load_errors: Mutex<HashMap<String, String>>,
    /// Target ids whose dialogs are always ours to answer; `None` means every page.
    ours: Option<Mutex<HashSet<String>>>,
    /// The tab a command of ours acts on now: the dialogs it raises are ours as well.
    driven: Mutex<Option<String>>,
    /// Open dialogs that are not ours, by target id.
    theirs: Mutex<HashMap<String, String>>,
    accept_dialogs: watch::Sender<bool>,
    /// Every open dialog, by target id, with the session that heard of it and so can answer it.
    dialogs: Mutex<HashMap<String, (SessionId, Value)>>,
    app_links: AppLinks,
}

/// Lines for the next tool result, oldest first, each with how often it came in a row.
#[derive(Debug, Default)]
struct Notices {
    lines: VecDeque<(String, usize)>,
    dropped: usize,
}

impl PageEvents {
    /// `all_pages` is for a browser nobody else uses. Otherwise only the pages named with
    /// [`Self::add_page`], the one in [`Self::drive`], and popups they open have their
    /// dialogs answered.
    pub(crate) fn new(all_pages: bool) -> Self {
        Self(Arc::new(Shared {
            notices: Mutex::default(),
            load_errors: Mutex::default(),
            ours: (!all_pages).then(Mutex::default),
            driven: Mutex::default(),
            theirs: Mutex::default(),
            accept_dialogs: watch::Sender::new(true),
            dialogs: Mutex::default(),
            app_links: AppLinks::default(),
        }))
    }

    pub(crate) fn app_links(&self) -> &AppLinks {
        &self.0.app_links
    }

    pub(crate) fn add_page(&self, target_id: &str) {
        if let Some(ours) = &self.0.ours {
            lock(ours).insert(target_id.to_owned());
        }
    }

    pub(crate) fn is_ours(&self, target_id: &str) -> bool {
        match &self.0.ours {
            Some(ours) => {
                lock(ours).contains(target_id) || lock(&self.0.driven).as_deref() == Some(target_id)
            }
            None => true,
        }
    }

    /// Names the tab a command of ours acts on, until it ends (`None`).
    pub(crate) fn drive(&self, target_id: Option<String>) {
        *lock(&self.0.driven) = target_id;
    }

    /// The dialog that holds this page and is not ours to answer.
    pub(crate) fn their_dialog(&self, target_id: &str) -> Option<String> {
        lock(&self.0.theirs).get(target_id).cloned()
    }

    pub(crate) fn note(&self, line: String) {
        let mut notices = lock(&self.0.notices);
        match notices.lines.back_mut() {
            Some((last, times)) if *last == line => *times += 1,
            _ => notices.lines.push_back((line, 1)),
        }
        if notices.lines.len() > MAX_NOTICES {
            let (_, times) = notices.lines.pop_front().unwrap_or_default();
            notices.dropped += times;
        }
    }

    /// Takes back one [`Self::note`].
    pub(crate) fn unnote(&self, line: &str) {
        let lines = &mut lock(&self.0.notices).lines;
        if let Some(at) = lines.iter().rposition(|(noted, _)| noted == line) {
            lines[at].1 -= 1;
            if lines[at].1 == 0 {
                lines.remove(at);
            }
        }
    }

    pub(crate) fn take_notices(&self) -> Vec<String> {
        let Notices { lines, dropped } = std::mem::take(&mut *lock(&self.0.notices));
        let dropped = (dropped > 0).then(|| format!("({dropped} earlier notices dropped)"));
        let lines = lines.into_iter().map(|(line, times)| match times {
            1 => line,
            _ => format!("{line} (x {times})"),
        });
        dropped.into_iter().chain(lines).collect()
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
            let owner = owner.read().await;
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
                            events.unnote(&line);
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
            Some("Page.javascriptDialogOpening") => {
                let (kind, text) = dialog_text(&params);
                lock(&self.0.theirs).insert(target_id, format!("{kind} is open: {text}"));
            }
            Some("Page.javascriptDialogClosed") => {
                open.remove(&event.session_id);
                lock(&self.0.theirs).remove(&target_id);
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
        let browser = browser.read().await;
        browser.execute_on_session(session_id, answer).await
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(5), sent).await,
        Ok(Ok(_))
    )
}

/// Its type, and its message quoted and clipped.
fn dialog_text(dialog: &Value) -> (&str, Value) {
    let kind = dialog["type"].as_str().unwrap_or("dialog");
    let message = dialog["message"].as_str().unwrap_or_default();
    let mut shown: String = message.chars().take(MAX_DIALOG_CHARS).collect();
    if message.chars().nth(MAX_DIALOG_CHARS).is_some() {
        shown.push('…');
    }
    (kind, shown.into())
}

fn dialog_line(dialog: &Value) -> String {
    let (kind, text) = dialog_text(dialog);
    format!("[dialog {kind}] {text} (accepted)")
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

    /// What [`crate::BrowserSession::take_notices`] would return now, with what is known of `tab`, for a
    /// client that acted over a connection of its own.
    pub async fn take_notices(&self, tab: Option<&str>) -> Vec<String> {
        // After the first answer this connection has heard of all that happened before, and after
        // the second it has been noted.
        let caught_up = async {
            let browser = self.browser.upgrade()?;
            let browser = browser.read().await;
            browser.version().await.ok()?;
            browser.version().await.ok()
        };
        let _ = tokio::time::timeout(Duration::from_secs(1), caught_up).await;
        let mut notices = self.events.take_notices();
        notices.extend(tab.and_then(|tab| self.events.app_links().untold(tab)));
        notices
    }

    /// Counts a tab that another client of ours opened as ours.
    pub fn add_tab(&self, target_id: &str) {
        self.events.add_page(target_id);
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
        events.drive(Some("theirs".into()));
        assert!(events.is_ours("ours") && events.is_ours("theirs"));
        events.drive(None);
        assert!(!events.is_ours("theirs"));
        assert!(PageEvents::new(true).is_ours("any"));
    }

    #[test]
    fn a_page_that_raises_dialogs_all_day_does_not_fill_the_next_result() {
        let events = PageEvents::new(true);
        for _ in 0..28_800 {
            events.note("expired".into());
        }
        events.unnote("expired");
        assert_eq!(events.take_notices(), ["expired (x 28799)"]);

        for n in 0..50 {
            events.note(format!("alert {n}"));
        }
        events.unnote("alert 49");
        let notices = events.take_notices();
        assert_eq!(notices.len(), MAX_NOTICES);
        assert_eq!(notices[0], "(30 earlier notices dropped)");
        assert_eq!(notices.last().unwrap(), "alert 48");
        assert_eq!(events.take_notices(), Vec::<String>::new());
    }
}
