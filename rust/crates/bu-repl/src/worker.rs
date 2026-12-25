//! The Python process that runs cells: finding an interpreter, starting it, talking to it, and
//! killing it together with everything its cells started.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::{OsStr, OsString},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{mpsc, oneshot, watch},
    task::{JoinHandle, JoinSet},
};

use crate::{host::Host, json::parse, state::StateDir, Mode};

const STARTUP: Duration = Duration::from_secs(30);

/// Calls waiting for the worker's report, by request id.
type Collects = Arc<Mutex<HashMap<u64, oneshot::Sender<Vec<Value>>>>>;

/// Cells that have not ended, by number, and whether the process is still there.
#[derive(Default)]
pub(crate) struct Running {
    pub cells: BTreeMap<u64, Instant>,
    pub exited: bool,
}

pub(crate) struct Worker {
    /// Leads its own process group. Reaped only when dropped, so its id cannot be reused earlier.
    child: Child,
    tx: mpsc::UnboundedSender<Value>,
    running: watch::Sender<Running>,
    collects: Collects,
    /// Id of the last collect sent, and of the last one whose answer arrived.
    collected: Mutex<(u64, u64)>,
    /// What to tell the model, when it was killed rather than exiting by itself.
    killed: Mutex<Option<String>>,
    host: Arc<Host>,
    tasks: [JoinHandle<()>; 2],
}

impl Worker {
    pub async fn start(mode: Mode, state: &StateDir, host: Arc<Host>) -> Result<Self, String> {
        let python = find_python(std::env::var_os("PATH").as_deref()).await?;
        state
            .prepare()
            .map_err(|error| format!("the Python worker's directory is not usable: {error}"))?;
        let failed = |why: String| {
            format!(
                "the Python worker did not start ({}): {why}",
                python.display()
            )
        };
        let mut command = Command::new(&python);
        if mode == Mode::Agent {
            command.current_dir(state.path());
        }
        let mut child = command
            .arg(state.script())
            .env_clear()
            .envs(std::env::vars_os().filter(|(name, _)| passes_to_cells(name)))
            .env("PYTHONUTF8", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| failed(error.to_string()))?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");

        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let writer = tokio::spawn(async move {
            while let Some(message) = rx.recv().await {
                let line = format!("{message}\n");
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let running = watch::Sender::new(Running::default());
        let collects = Collects::default();
        let (ready, started) = oneshot::channel();
        let reader = tokio::spawn({
            let (tx, running, collects) = (tx.clone(), running.clone(), collects.clone());
            let host = host.clone();
            async move {
                let mut ready = Some(ready);
                let mut lines = BufReader::new(stdout);
                let mut line = Vec::new();
                // Dropped with this task: a dead worker has nobody waiting for its answers.
                let mut requests = JoinSet::new();
                while matches!(lines.read_until(b'\n', &mut line).await, Ok(1..)) {
                    let message = parse(&String::from_utf8_lossy(&line)).unwrap_or_default();
                    line.clear();
                    while requests.try_join_next().is_some() {}
                    match message["type"].as_str().unwrap_or_default() {
                        "ready" => drop(ready.take().map(|ready| ready.send(()))),
                        "done" => running.send_modify(|running| {
                            running
                                .cells
                                .remove(&message["n"].as_u64().unwrap_or_default());
                            if running.cells.is_empty() {
                                host.hold_dialogs(false);
                            }
                        }),
                        "collected" => {
                            let id = message["id"].as_u64().unwrap_or_default();
                            if let Some(reply) = lock(&collects).remove(&id) {
                                let cells = message["cells"].as_array().cloned();
                                let _ = reply.send(cells.unwrap_or_default());
                            }
                        }
                        _ => {
                            let (host, tx) = (host.clone(), tx.clone());
                            requests.spawn(async move {
                                let mut reply = match host.answer(&message).await {
                                    Ok(result) => json!({ "result": result }),
                                    Err(failure) => failure.reply(),
                                };
                                reply["op"] = "reply".into();
                                reply["id"] = message["id"].clone();
                                let _ = tx.send(reply);
                            });
                        }
                    }
                }
                host.hold_dialogs(false);
                lock(&collects).clear();
                running.send_modify(|running| running.exited = true);
            }
        });
        let worker = Self {
            child,
            tx,
            running,
            collects,
            collected: Mutex::default(),
            killed: Mutex::default(),
            host,
            tasks: [writer, reader],
        };
        worker.send(json!({ "agent": mode == Mode::Agent, "state": state.path() }));
        match tokio::time::timeout(STARTUP, started).await {
            Ok(Ok(())) => Ok(worker),
            Ok(Err(_)) => Err(failed("it exited. It needs Python 3.9 or newer".into())),
            Err(_) => Err(failed(format!("no answer in {} s", STARTUP.as_secs()))),
        }
    }

    fn send(&self, message: Value) {
        let _ = self.tx.send(message);
    }

    pub fn run(&self, n: u64, op: &str, code: &str) {
        self.running.send_modify(|running| {
            running.cells.insert(n, Instant::now());
        });
        self.send(json!({ "op": op, "n": n, "code": code }));
    }

    /// Waits until cell `n`, or every cell, has ended; also returns at `deadline` or when the
    /// process ends.
    pub async fn wait(&self, n: Option<u64>, deadline: tokio::time::Instant) {
        let mut running = self.running.subscribe();
        let ended = running.wait_for(|running| {
            running.exited
                || n.map_or(running.cells.is_empty(), |n| {
                    !running.cells.contains_key(&n)
                })
        });
        let _ = tokio::time::timeout_at(deadline, ended).await;
    }

    /// What every cell printed since the last answer that arrived. `None` when the interpreter is
    /// too busy to say, such as inside a C extension that never yields.
    pub async fn collect(&self) -> Option<Vec<Value>> {
        let (reply, response) = oneshot::channel();
        let (id, ack) = {
            let mut collected = lock(&self.collected);
            collected.0 += 1;
            *collected
        };
        lock(&self.collects).insert(id, reply);
        self.send(json!({ "op": "collect", "id": id, "ack": ack }));
        let cells = tokio::time::timeout(Duration::from_secs(2), response)
            .await
            .ok()?
            .ok()?;
        lock(&self.collected).1 = id;
        Some(cells)
    }

    pub fn is_idle(&self) -> bool {
        let running = self.running.borrow();
        running.exited || running.cells.is_empty()
    }

    /// What to tell the model once the process is gone, and when each cell it took along started.
    pub fn end(&self) -> Option<(String, BTreeMap<u64, Instant>)> {
        let running = self.running.borrow();
        let killed = lock(&self.killed).clone();
        (killed.is_some() || running.exited).then(|| {
            let told = killed.unwrap_or_else(|| crate::restarted("The REPL worker exited"));
            (told, running.cells.clone())
        })
    }

    /// Kills the process and everything its cells started: a survivor could keep driving the page.
    pub fn kill(&self, tell: String) {
        lock(&self.killed).get_or_insert(tell);
        self.kill_group();
        self.tasks.iter().for_each(JoinHandle::abort);
        self.host.hold_dialogs(false);
        self.running.send_modify(|running| running.exited = true);
    }

    fn kill_group(&self) {
        if let Some(pid) = self.child.id() {
            // SAFETY: kill(2) only takes integers; the group is the one this worker leads.
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.kill_group();
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

/// The first usable `python3` on `path`.
async fn find_python(path: Option<&OsStr>) -> Result<PathBuf, String> {
    let mut stub = false;
    // Absolute directories only: an empty entry means the working directory, which can hold anything.
    let dirs = std::env::split_paths(path.unwrap_or_default()).filter(|dir| dir.is_absolute());
    for dir in dirs {
        let python = dir.join("python3");
        let runs = python
            .metadata()
            .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0);
        if !runs {
            continue;
        }
        if cfg!(target_os = "macos")
            && python == Path::new("/usr/bin/python3")
            && !developer_tools_installed().await
        {
            stub = true;
            continue;
        }
        return Ok(python);
    }
    Err(if stub {
        "python3 is only macOS's installer stub here. Run `xcode-select --install`, or install Python 3.9 or newer and put it on this server's PATH".into()
    } else {
        "there is no python3 on this server's PATH. Install Python 3.9 or newer, or start the server with a PATH that has it".into()
    })
}

/// Without the Command Line Tools, running `/usr/bin/python3` opens an installer window.
async fn developer_tools_installed() -> bool {
    Command::new("/usr/bin/xcode-select")
        .arg("-p")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|status| status.success())
}

/// Cells see an allowlist of the server's environment, never its keys or a CDP address that can
/// carry a token. This keeps them out of printed output; it is not a sandbox.
fn passes_to_cells(name: &OsString) -> bool {
    const ALLOWED: &[&str] = &[
        "PATH",
        "HOME",
        "USER",
        "USERNAME",
        "LOGNAME",
        "SHELL",
        "TERM",
        "TMPDIR",
        "TEMP",
        "TMP",
        "LANG",
        "LANGUAGE",
        "TZ",
        "XDG_CONFIG_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CACHE_HOME",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "PYTHONPATH",
        "VIRTUAL_ENV",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "REQUESTS_CA_BUNDLE",
        "CURL_CA_BUNDLE",
    ];
    let name = name.to_string_lossy().to_uppercase();
    let secret = ["KEY", "TOKEN", "SECRET", "PASSW", "CREDENTIAL", "AUTH"]
        .iter()
        .any(|word| name.contains(word));
    !secret && (ALLOWED.contains(&name.as_str()) || name.starts_with("LC_"))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_get_no_credentials_from_the_environment() {
        let passes = |name: &str| passes_to_cells(&name.into());
        for name in ["PATH", "HOME", "LC_ALL", "https_proxy", "PYTHONPATH"] {
            assert!(passes(name), "{name}");
        }
        for name in [
            "BROWSER_USE_LLM_API_KEY",
            "BROWSER_USE_CDP_URL",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_PROFILE",
            "LC_API_TOKEN",
            "BU_CDP_WS",
            "DATABASE_URL",
            "SSH_AUTH_SOCK",
        ] {
            assert!(!passes(name), "{name}");
        }
    }

    #[tokio::test]
    async fn a_missing_python_is_named() {
        let dir = StateDir::create().unwrap();
        let planted = dir.path().join("python3");
        std::fs::write(&planted, "").unwrap();
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().as_os_str();
        assert_eq!(find_python(Some(path)).await, Ok(planted.clone()));
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = find_python(Some(path)).await.unwrap_err();
        std::fs::remove_file(planted).unwrap();
        assert_eq!(find_python(Some(OsStr::new("."))).await, Err(error.clone()));
        assert!(
            error.contains("no python3 on this server's PATH"),
            "{error}"
        );
    }
}
