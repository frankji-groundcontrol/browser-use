//! JavaScript dialogs on the tabs cells drive. An open one freezes its page.
//!
//! The REPL's own session hears of a dialog, and can answer it, only if it was attached to the tab
//! when the dialog opened. For any other the server's own connection knows and answers.

use std::{collections::HashMap, time::Duration};

use serde_json::{json, Value};

use crate::{
    cdp::Cdp,
    host::{Host, OPTIONAL},
    Failure,
};

pub(crate) const ANSWER: &str = "Page.handleJavaScriptDialog";

/// An open dialog: the tab it is in, and what `Page.javascriptDialogOpening` said of it.
pub(crate) type Open = (String, Value);

impl Host {
    /// The open dialogs of the tabs the REPL holds, by tab.
    pub fn open_dialogs(&self) -> HashMap<String, Value> {
        let mut known = self.actor.open_dialogs();
        let state = self.state();
        let dialogs = state.tabs.iter().filter_map(|(id, tab)| {
            // The other connection hears a little later that one was answered.
            let dialog = match tab.session {
                Some(_) => tab.dialog.clone(),
                None => known.remove(id),
            };
            Some((id.clone(), dialog?))
        });
        dialogs.collect()
    }

    /// The dialog that freezes `tab`: its own, or that of its popup or opener, which share a
    /// renderer with it.
    pub fn dialog_over(&self, tab: &str) -> Option<Open> {
        let mut open = self.open_dialogs();
        if let Some(dialog) = open.remove(tab) {
            return Some((tab.to_owned(), dialog));
        }
        let state = self.state();
        let opener = |tab: &str| state.targets.get(tab)?["openerId"].as_str();
        open.into_iter()
            .find(|(other, _)| opener(other) == Some(tab) || opener(tab) == Some(other.as_str()))
    }

    /// How long to wait for a step on `tab` that may fail. On a frozen one it is only sent: Chrome
    /// does it once the dialog is answered.
    pub fn patience(&self, tab: &str) -> Duration {
        match self.dialog_over(tab) {
            Some(_) => Duration::ZERO,
            None => OPTIONAL,
        }
    }

    /// Why a call on `tab` failed: the dialog, named with its tab when that is another one.
    pub fn held_by(&self, tab: &str, (at, dialog): Open, cause: Option<Value>) -> Failure {
        Failure::Dialog {
            dialog,
            tab: (at != tab).then_some(at),
            cause,
        }
    }

    /// `Page.handleJavaScriptDialog`.
    pub async fn answer_dialog(
        &self,
        cdp: &Cdp,
        tab: &str,
        session: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let held = |host: &Self| {
            host.state()
                .tabs
                .get(tab)
                .and_then(|tab| tab.dialog.clone())
        };
        let before = held(self);
        let answered = cdp
            .call(Some(session), ANSWER, params.clone(), timeout)
            .await;
        // Not to this session, or not any more.
        let none = matches!(&answered, Err(Failure::Cdp(error)) if error.to_string().contains("No dialog is showing"));
        if !none {
            return answered;
        }
        let accept = params["accept"] == true;
        let text = params["promptText"].as_str().map(str::to_owned);
        let elsewhere = self.actor.answer_dialog(tab, accept, text).await;
        if held(self) == before {
            if let Some(tab) = self.state().tabs.get_mut(tab) {
                tab.dialog = None;
            }
        }
        match elsewhere {
            true => Ok(json!({})),
            false => answered,
        }
    }

    /// Tells the model of dialogs it could not have heard of: those of tabs that are not current.
    pub fn dialog_notices(&self) -> Vec<String> {
        let mut open = self.open_dialogs();
        if let Some(tab) = &self.state().current {
            open.remove(tab);
        }
        let mut open: Vec<_> = open.into_iter().collect();
        open.sort_by(|(a, _), (b, _)| a.cmp(b));
        open.into_iter()
            .map(|(tab, dialog)| {
                let kind = dialog["type"].as_str().unwrap_or("dialog");
                let message = dialog["message"].as_str().unwrap_or_default();
                let message: String = message.chars().take(200).collect();
                format!(
                    "[A JavaScript {kind} is open in tab {tab} ({message:?}) and freezes it: switch_tab({tab:?}), then \
                     cdp(\"{ANSWER}\", accept=True) or accept=False.]"
                )
            })
            .collect()
    }
}
