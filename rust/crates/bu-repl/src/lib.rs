//! A persistent Python REPL that drives the server's browser: `browser_exec` and the agent's cells.
//!
//! Python runs in one long-lived child process. It holds no browser connection: every helper asks
//! this process, which sends each DevTools command itself, so the URL policy is enforced here and
//! the browser outlives a killed cell.

use std::{
    fmt,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};

use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bu_actor::ActorHandle;
use serde_json::{json, Value};
use tokio::time::Instant;

mod cdp;
mod commands;
mod dialogs;
mod downloads;
mod events;
mod host;
mod http;
mod json;
mod policy;
mod state;
mod tabs;
mod worker;

use host::Host;
use state::StateDir;
use worker::Worker;

pub use policy::{explained, ONLY_IN_OUR_TABS};

/// Longest output kept inline; the rest is on disk. The worker applies the same number.
const MAX_OUTPUT_CHARS: usize = 12_000;
const EVAL_TIMEOUT: Duration = Duration::from_secs(120);

/// How cells behave. The two never share a namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `browser_exec`: plain `exec()`, only printed text comes back, and a cell that outlives its
    /// call keeps running.
    Mcp,
    /// The agent's code cells: the last expression is shown, `await` works at top level,
    /// screenshots come back as images, and a cell past its timeout is killed with the worker.
    /// They run in [`Repl::workspace`].
    Agent,
}

/// What one call returned.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct CellOutcome {
    /// What the cell printed, then its traceback if it failed; at most 12,000 characters, then the
    /// path of the full text and why it failed. In [`Mode::Agent`] it also holds the notices.
    pub output: String,
    pub failed: bool,
    /// The call ended first and the code runs on ([`Mode::Mcp`] only).
    pub still_running: bool,
    /// Since the cell started.
    pub seconds: f64,
    /// PNG, JPEG or WebP bytes, at most four ([`Mode::Agent`] only).
    pub images: Vec<Vec<u8>>,
    /// Cells that outlived an earlier call ([`Mode::Mcp`] only), oldest first.
    pub earlier: Vec<EarlierCell>,
    /// Facts about the browser or the REPL that the model must know, one line each.
    pub notices: Vec<String>,
    /// The cell found no browser and none could be started or attached.
    pub browser_gone: bool,
}

/// A cell from an earlier call: what it printed since, and whether it ended.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct EarlierCell {
    pub output: String,
    pub failed: bool,
    pub still_running: bool,
    pub seconds: f64,
}

/// Why a helper's request failed, which decides the exception the cell sees.
#[derive(Debug)]
pub(crate) enum Failure {
    /// Chrome's own error object.
    Cdp(Value),
    Timeout(String),
    Dialog {
        dialog: Value,
        /// The tab it is open in, when that is not the one the command was for.
        tab: Option<String>,
        cause: Option<Value>,
    },
    Blocked(String),
    Browser(String),
    Lost,
    Url(String),
    Runtime(String),
}

impl Failure {
    fn reply(self) -> Value {
        let (kind, error) = match self {
            Self::Cdp(error) => ("cdp", error),
            Self::Timeout(text) => ("timeout", text.into()),
            Self::Dialog { dialog, tab, cause } => (
                "dialog",
                json!({ "dialog": dialog, "tab": tab, "cause": cause }),
            ),
            Self::Blocked(text) => ("blocked", text.into()),
            Self::Browser(text) => ("browser", text.into()),
            Self::Lost => (
                "lost",
                "browser connection lost: the browser ended or closed the connection. The next call connects again; Python variables are kept.".into(),
            ),
            Self::Url(text) => ("url", text.into()),
            Self::Runtime(text) => ("runtime", text.into()),
        };
        json!({ "kind": kind, "error": error })
    }

    fn text(self) -> String {
        match self.reply()["error"].take() {
            Value::String(text) => text,
            error => error.to_string(),
        }
    }
}

/// One persistent Python namespace. Clones share it; the last one dropped kills the worker.
#[derive(Clone)]
pub struct Repl(Arc<Inner>);

struct Inner {
    mode: Mode,
    actor: ActorHandle,
    /// Created with the first cell, so a server that runs none leaves nothing on disk.
    session: Mutex<Option<Session>>,
    /// Held while a call is served, never by a cell that outlived one.
    call: tokio::sync::Mutex<()>,
    cells: AtomicU64,
}

#[derive(Clone)]
struct Session {
    // Declared before `state`: the worker goes before its script does.
    worker: Option<Arc<Worker>>,
    host: Arc<Host>,
    state: Arc<StateDir>,
}

impl fmt::Debug for Repl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Repl")
            .field("mode", &self.0.mode)
            .finish_non_exhaustive()
    }
}

/// Kills the worker unless the call finished: dropping an agent's cell must stop it.
struct KillUnlessDone(Option<Arc<Worker>>);

impl Drop for KillUnlessDone {
    fn drop(&mut self) {
        if let Some(worker) = &self.0 {
            worker.kill(restarted("The cell was cancelled"));
        }
    }
}

impl Repl {
    /// Drives the browser behind `actor`, on the same tab as its other commands. Starts nothing.
    pub fn new(actor: ActorHandle, mode: Mode) -> Self {
        Self(Arc::new(Inner {
            mode,
            actor,
            session: Mutex::default(),
            call: tokio::sync::Mutex::default(),
            cells: AtomicU64::new(0),
        }))
    }

    /// Runs `code` in the persistent namespace and replies within `timeout`, which includes waiting
    /// for a call before this one. Failures are in the outcome, never an `Err`.
    ///
    /// [`Mode::Mcp`]: code still running then keeps running and `still_running` is set. Empty code
    /// waits for every cell still running; with none, the outcome is empty. Dropping the future
    /// leaves the cell running and its output for the next call; a call dropped before its turn
    /// never runs.
    ///
    /// [`Mode::Agent`]: code still running then is killed together with the worker, so `failed` is
    /// set and variables are lost. Dropping the future kills it too.
    pub async fn exec(&self, code: &str, timeout: Duration) -> CellOutcome {
        self.call("exec", code, timeout).await.0
    }

    /// The JSON value of one expression over existing variables, for results too long to repeat.
    pub async fn eval(&self, expression: &str) -> Result<Value> {
        let (outcome, value) = self.call("eval", expression, EVAL_TIMEOUT).await;
        if outcome.failed || outcome.still_running {
            return Err(anyhow!(outcome.output));
        }
        Ok(value)
    }

    /// Whether a cell is running, including one that outlived its call.
    pub fn is_running(&self) -> bool {
        let session = self.session();
        let worker = session.as_ref().and_then(|session| session.worker.as_ref());
        worker.is_some_and(|worker| !worker.is_idle())
    }

    /// The value last saved with `checkpoint(..., partial=True)`: `{"file", "value"}`. A value that
    /// cannot be read is its JSON text.
    pub fn partial(&self) -> Option<Value> {
        let path = self.session().as_ref()?.state.path().join("partial.json");
        let mut saved = json::value(&std::fs::read_to_string(path).ok()?).ok()?;
        if let Ok(value) = json::value(saved["value"].as_str()?) {
            saved["value"] = value;
        }
        Some(saved)
    }

    /// The directory [`Mode::Agent`] cells run in, made now if need be. `downloads/` in it shows the
    /// files the browser saves. It outlives the REPL if a cell left something there.
    pub fn workspace(&self) -> Result<PathBuf> {
        let session = self.opened().map_err(|error| anyhow!(error))?;
        // As os.getcwd() spells it: the temporary directory is a symlink on macOS.
        Ok(session.state.path().canonicalize()?)
    }

    /// The pages its tabs have shown, in order, each once.
    pub fn visited(&self) -> Vec<String> {
        let session = self.session();
        session
            .as_ref()
            .map_or_else(Vec::new, |session| session.host.state().visited.clone())
    }

    /// Kills the worker with everything its cells started and drops the browser connection. The
    /// next call starts over.
    pub async fn close(&self) {
        if let Some(session) = self.session().as_ref() {
            session.host.disconnect();
            if let Some(worker) = &session.worker {
                worker.kill(
                    "The REPL was stopped together with its browser: Python variables are lost; files survive."
                        .into(),
                );
            }
            // Not left to Drop: a server stopped by a signal exits without it.
            session.state.clean();
        }
    }

    fn session(&self) -> MutexGuard<'_, Option<Session>> {
        self.0
            .session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn call(&self, op: &str, code: &str, timeout: Duration) -> (CellOutcome, Value) {
        let deadline = Instant::now() + timeout;
        let Ok(_call) = tokio::time::timeout_at(deadline, self.0.call.lock()).await else {
            let text = format!(
                "Not run: an earlier browser_exec call still held the browser after {:.0} s. Call again.",
                timeout.as_secs_f64()
            );
            let outcome = CellOutcome {
                output: text,
                failed: true,
                ..CellOutcome::default()
            };
            return (outcome, Value::Null);
        };
        let mut outcome = CellOutcome::default();
        self.bury(&mut outcome, None);
        let new = op == "eval" || self.0.mode == Mode::Agent || !code.trim().is_empty();
        let session = match self.live(new).await {
            Ok(Some(session)) => session,
            Ok(None) => {
                outcome.failed = !outcome.earlier.is_empty();
                return (outcome, Value::Null);
            }
            Err(error) => {
                outcome.failed = true;
                outcome.output = format!("Error: {error}");
                return (outcome, Value::Null);
            }
        };
        let worker = session.worker.clone().expect("live() returns a worker");
        let n = new.then(|| self.0.cells.fetch_add(1, Ordering::Relaxed) + 1);
        let agent = self.0.mode == Mode::Agent;
        let mut guard = KillUnlessDone(agent.then(|| worker.clone()));
        if let Some(n) = n {
            session.host.begin_cell();
            worker.run(n, op, code);
        }
        worker.wait(n, deadline).await;
        if agent && !worker.is_idle() {
            let why = format!("Cell timed out after {}s", timeout.as_secs_f64());
            worker.kill(restarted(&why));
        }
        guard.0 = None;
        let (resets, notices) = session.host.settle().await;
        outcome.browser_gone = session.host.state().unreachable;

        let mut value = Value::Null;
        match worker.end() {
            Some((told, _)) => {
                outcome.failed = true;
                outcome.output = match n {
                    Some(n) if agent => {
                        let printed = printed_before_the_end(&session.state, n);
                        format!("{printed}\nError: {told} Actions may already have happened; inspect before retrying.")
                            .trim_start()
                            .to_owned()
                    }
                    Some(_) => told,
                    None => String::new(),
                };
                self.bury(&mut outcome, n);
            }
            None => match worker.collect().await {
                Some(cells) => {
                    for cell in cells {
                        let output = cell["output"].as_str().unwrap_or_default().to_owned();
                        let failed = cell["failed"] == true;
                        let still_running = cell["ended"] != true;
                        let seconds = cell["seconds"].as_f64().unwrap_or_default();
                        if cell["n"].as_u64() == n {
                            (outcome.output, outcome.failed) = (output, failed);
                            (outcome.still_running, outcome.seconds) = (still_running, seconds);
                            outcome.images = cell["images"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|image| BASE64.decode(image.as_str()?).ok())
                                .collect();
                            match json::value(cell["value"].as_str().unwrap_or("null")) {
                                Ok(read) => value = read,
                                Err(error) => {
                                    outcome.failed = true;
                                    outcome.output = format!("this value cannot be delivered as it is: {error}. Deliver json.dumps(...) of it, or a flatter value.");
                                }
                            }
                        } else {
                            outcome.failed |= n.is_none() && failed;
                            outcome.earlier.push(EarlierCell {
                                output,
                                failed,
                                still_running,
                                seconds,
                            });
                        }
                    }
                }
                None => {
                    outcome.still_running = true;
                    outcome.seconds = timeout.as_secs_f64();
                }
            },
        }
        if agent {
            // One text for the model. Resets first: output after a blocked click can read as success.
            let notices: Vec<_> = notices
                .into_iter()
                .chain(outcome.notices.drain(..))
                .collect();
            for reset in resets.into_iter().rev() {
                outcome.output.insert_str(0, &format!("{reset}\n"));
            }
            for notice in notices {
                if !outcome.output.is_empty() && !outcome.output.ends_with('\n') {
                    outcome.output.push('\n');
                }
                outcome.output.push_str(&notice);
            }
        } else {
            outcome.notices.extend(resets.into_iter().chain(notices));
            outcome.notices.extend(session.host.browser_note());
            // Nobody asks for it here, and a server can run for weeks.
            session.host.state().visited.clear();
        }
        (outcome, value)
    }

    /// Reports the cells a dead worker took along, except `told`, and forgets the worker.
    fn bury(&self, outcome: &mut CellOutcome, told: Option<u64>) {
        let mut session = self.session();
        let Some(session) = session.as_mut() else {
            return;
        };
        let Some((why, cells)) = session.worker.as_ref().and_then(|worker| worker.end()) else {
            return;
        };
        session.worker = None;
        if told.is_none() && cells.is_empty() {
            outcome.notices.push(format!("[{why}]"));
        }
        for (_, started) in cells.into_iter().filter(|(n, _)| Some(*n) != told) {
            outcome.earlier.push(EarlierCell {
                output: why.clone(),
                failed: true,
                still_running: false,
                seconds: started.elapsed().as_secs_f64(),
            });
        }
    }

    /// The session as it is, or a new one without a worker.
    fn opened(&self) -> Result<Session, String> {
        let mut session = self.session();
        match &*session {
            // Gone after close(), or when the system cleared out its temporary directory.
            Some(session) if session.worker.is_some() || session.state.path().is_dir() => {
                return Ok(session.clone())
            }
            _ => {}
        }
        let state = StateDir::create()
            .map_err(|error| format!("no directory for the Python worker: {error}"))?;
        let new = Session {
            worker: None,
            host: Host::new(
                self.0.actor.clone(),
                (self.0.mode == Mode::Agent).then(|| (state.downloads(), state.created())),
            ),
            state: Arc::new(state),
        };
        Ok(session.insert(new).clone())
    }

    /// The session with a worker in it, started if `start` says so. Callers hold the call lock.
    async fn live(&self, start: bool) -> Result<Option<Session>, String> {
        if !start {
            let session = self.session().clone();
            return Ok(session.filter(|session| session.worker.is_some()));
        }
        let mut session = self.opened()?;
        if session.worker.is_some() {
            return Ok(Some(session));
        }
        let worker = Worker::start(self.0.mode, &session.state, session.host.clone()).await?;
        session.worker = Some(Arc::new(worker));
        *self.session() = Some(session.clone());
        Ok(Some(session))
    }
}

fn restarted(why: &str) -> String {
    format!("{why}. The REPL restarted: Python variables are lost; files, checkpoints and browser state survive.")
}

/// The start of a killed cell's output: it may have printed gigabytes before it hung.
fn printed_before_the_end(state: &StateDir, n: u64) -> String {
    use std::io::Read;

    let path = state.cell_output(n);
    let mut head = Vec::new();
    if let Ok(file) = std::fs::File::open(&path) {
        let _ = file
            .take(4 * MAX_OUTPUT_CHARS as u64 + 4)
            .read_to_end(&mut head);
    }
    let text = String::from_utf8_lossy(&head);
    match text.char_indices().nth(MAX_OUTPUT_CHARS) {
        Some((end, _)) => format!(
            "{}\n[Truncated. Full captured output: {}]",
            &text[..end],
            path.display()
        ),
        None => {
            let _ = std::fs::remove_file(path);
            text.into_owned()
        }
    }
}

#[cfg(all(test, feature = "live-chrome"))]
mod app_link_tests;
#[cfg(all(test, feature = "live-chrome"))]
mod deep_tests;
#[cfg(all(test, feature = "live-chrome"))]
mod guard_tests;
#[cfg(test)]
mod helper_tests;
#[cfg(all(test, feature = "live-chrome"))]
mod live_tests;
#[cfg(test)]
mod test_server;
#[cfg(test)]
mod tests;
