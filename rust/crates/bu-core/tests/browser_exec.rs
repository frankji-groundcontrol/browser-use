//! `browser_exec` through the real binary: what reaches the protocol stream, and what is left
//! running once the server is gone. Needs `python3`, no browser.
#![cfg(unix)]

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{channel, Receiver},
    time::{Duration, Instant},
};

use serde_json::{json, Value};

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    /// Every line of standard output, parsed: a line that is not JSON fails the test.
    replies: Receiver<Value>,
}

impl Server {
    fn start(environment: &[(&str, &str)]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_browser-use-rs"))
            .arg("--cli-mcp")
            .env("BROWSER_USE_ENV_FILE", "/nonexistent/browser-use-mcp-proof")
            .env_remove("BROWSER_USE_CDP_URL")
            .env_remove("BROWSER_USE_DISABLE_EXEC")
            .envs(environment.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, replies) = channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = tx.send(serde_json::from_str(&line).unwrap_or(Value::String(line)));
            }
        });
        let mut server = Self {
            stdin: child.stdin.take(),
            child,
            replies,
        };
        server.send(json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}));
        assert_eq!(
            server.reply()["result"]["serverInfo"]["name"],
            "browser-use"
        );
        server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        server
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    fn start_code(&mut self, code: &str) {
        self.send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "browser_exec", "arguments": {"code": code}}}));
    }

    fn reply(&self) -> Value {
        self.replies.recv_timeout(Duration::from_secs(40)).unwrap()
    }

    fn exec(&mut self, code: &str) -> (String, bool) {
        self.start_code(code);
        let result = self.reply()["result"].take();
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (text, result["isError"] == true)
    }

    fn tools(&mut self) -> Vec<String> {
        self.send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let reply = self.reply();
        let tools = reply["result"]["tools"].as_array().unwrap();
        tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("bu-core-{name}-{}", std::process::id()))
}

#[test]
fn a_cell_and_its_child_die_with_the_server_however_it_ends() {
    for end in ["EOF", "TERM", "KILL"] {
        let path = scratch(&format!("heartbeat-{end}"));
        let beat = format!(
            "import time\nwhile True:\n    open({path:?}, 'a').write('x'); time.sleep(0.05)"
        );
        let mut server = Server::start(&[]);
        server.start_code(&format!(
            "import subprocess, sys\nsubprocess.Popen([sys.executable, '-c', {beat:?}])\n{beat}"
        ));
        let size = |path: &Path| std::fs::metadata(path).map_or(0, |file| file.len());
        let began = Instant::now();
        while size(&path) < 10 {
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "the cell never ran"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        if end == "EOF" {
            drop(server.stdin.take());
        } else {
            let pid = server.child.id().to_string();
            assert!(Command::new("kill")
                .args([&format!("-{end}"), &pid])
                .status()
                .unwrap()
                .success());
        }
        server.child.wait().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let left = size(&path);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(left, size(&path), "{end}: something still runs");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn nothing_a_cell_prints_reaches_the_protocol_stream() {
    let mut server = Server::start(&[]);
    let (text, failed) = server.exec(
        "import os, sys, threading, time\nthreading.Thread(target=lambda: (time.sleep(0.4), print('LATE'))).start()\nos.system('echo CHILD'); os.write(1, b'RAW\\n')\nsys.__stdout__.write('DUNDER\\n'); sys.__stdout__.flush()\ntry: input()\nexcept EOFError: print('mine')",
    );
    assert_eq!((text.as_str(), failed), ("mine\n", false));
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(server.exec("print('next')").0, "next\n");
    let mut stderr = server.child.stderr.take().unwrap();
    drop(server.stdin.take());
    assert!(server.child.wait().unwrap().success());
    let mut errors = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut errors).unwrap();
    for text in ["LATE", "CHILD", "RAW", "DUNDER"] {
        assert!(errors.contains(text), "{text} is not on stderr: {errors}");
    }
    assert!(
        server.replies.try_recv().is_err(),
        "something else was written"
    );
}

#[test]
fn a_missing_python_or_browser_is_one_line_and_leaves_the_other_tools() {
    let empty = scratch("empty-path");
    std::fs::create_dir_all(&empty).unwrap();
    let mut server = Server::start(&[("PATH", empty.to_str().unwrap())]);
    assert_eq!(server.tools().len(), 23);
    let (text, failed) = server.exec("print(1)");
    assert!(failed);
    assert_eq!(text, "Error: there is no python3 on this server's PATH. Install Python 3.9 or newer, or start the server with a PATH that has it");
    std::fs::remove_dir(empty).unwrap();

    let broken = scratch("broken-chrome");
    std::fs::write(
        &broken,
        "#!/bin/sh\necho 'cannot open display' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut server = Server::start(&[
        (
            "PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH",
            broken.to_str().unwrap(),
        ),
        ("BROWSER_USE_LLM_API_KEY", "leaked"),
    ]);
    let (text, failed) = server.exec("print('before'); page_info()");
    assert!(failed);
    let error = text.strip_prefix("before\n").unwrap();
    assert!(error.starts_with("Error: No browser to drive: this server's own Chromium could not start: failed to launch Chromium: "), "{text}");
    assert!(error.contains("uvx playwright install chromium"), "{text}");
    assert_eq!(error.lines().count(), 1, "{text}");
    assert_eq!(
        server
            .exec("import os; print('leaked' in str(os.environ))")
            .0,
        "False\n"
    );
    std::fs::remove_file(broken).unwrap();
}

#[test]
fn the_tool_can_be_switched_off() {
    let mut server = Server::start(&[("BROWSER_USE_DISABLE_EXEC", "true")]);
    let tools = server.tools();
    assert_eq!(tools.len(), 21);
    assert!(!tools.contains(&"browser_exec".to_owned()));
    // It runs Python too.
    assert!(!tools.contains(&"retry_with_browser_use_agent".to_owned()));
    let (text, failed) = server.exec("print(1)");
    assert!(
        failed && text.contains("BROWSER_USE_DISABLE_EXEC"),
        "{text}"
    );
}

#[test]
fn page_text_prints_whatever_the_locale_is() {
    let mut server = Server::start(&[("LC_ALL", "en_US.ISO8859-1"), ("LANG", "C")]);
    let code = "import subprocess, sys\nprint('日本語 \u{1F642}')\nprint(subprocess.run([sys.executable, '-c', 'print(\"é 日本\")'], capture_output=True).stdout.decode())";
    assert_eq!(server.exec(code).0, "日本語 \u{1F642}\né 日本\n\n");
}
