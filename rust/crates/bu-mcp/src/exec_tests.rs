use std::time::Duration;

use bu_actor::BrowserUrlPolicy;
use rmcp::{
    model::{CallToolRequestParams, CallToolResult},
    ServerHandler, ServiceExt,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};

use crate::BrowserUseMcpServer;

/// For a cell that starts Python: a loaded machine can take seconds for that.
const LONG: Duration = Duration::from_secs(30);

pub(crate) fn server(budget: Duration) -> BrowserUseMcpServer {
    let mut server = BrowserUseMcpServer::new();
    server.exec.budget = budget;
    server
}

async fn exec(server: &BrowserUseMcpServer, arguments: Value) -> CallToolResult {
    let request = CallToolRequestParams::new("browser_exec")
        .with_arguments(arguments.as_object().unwrap().clone());
    server.call_browser_tool(request).await.unwrap()
}

/// The text blocks, and whether the call failed.
fn shown(result: &CallToolResult) -> (Vec<String>, bool) {
    let blocks = result.content.iter().map(|block| {
        let text = block.as_text().expect("browser_exec returns text only");
        text.text.clone()
    });
    (blocks.collect(), result.is_error.unwrap_or(false))
}

async fn run(server: &BrowserUseMcpServer, code: &str) -> (Vec<String>, bool) {
    shown(&exec(server, json!({ "code": code })).await)
}

#[test]
fn the_tool_keeps_upstreams_schema_and_states_the_risk() {
    let tool = super::tool();
    assert_eq!(
        serde_json::to_value(tool.input_schema.as_ref()).unwrap(),
        json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "Python code to execute; \"\" waits for code an earlier call left running"
                }
            },
            "required": ["code"]
        })
    );
    let description = tool.description.unwrap();
    assert!(description.contains("runs on this machine as the user"));
    assert!(description.contains("replies within 50 s"));
}

#[tokio::test]
async fn instructions_teach_the_tools_that_exist() {
    let mut server = server(Duration::from_secs(5));
    let text = server.get_info().instructions.unwrap();
    assert!(text.len() < 2_000, "{} bytes", text.len());
    for wanted in ["browser_exec", "new_tab(url)", "as the user"] {
        assert!(text.contains(wanted), "{wanted}");
    }
    for absent in [
        "start_remote_daemon",
        "browser_login",
        "browser_feedback",
        "captcha",
        "about:blank",
    ] {
        assert!(!text.contains(absent), "{absent}");
    }
    let policy = BrowserUrlPolicy {
        allowed_domains: vec!["example.com".into()],
        ..Default::default()
    };
    server.actor.set_policy(policy).await.unwrap();
    let text = server.get_info().instructions.unwrap();
    assert!(
        text.contains("may only open example.com")
            && text.contains("is blocked, and the tab keeps")
    );

    let policy = BrowserUrlPolicy {
        prohibited_domains: vec!["127.*".into(), "*.example.com".into()],
        ..Default::default()
    };
    let attached = crate::exec::instructions(&server.exec, &policy, true);
    assert!(
        attached.ends_with(
            "The browser must not open 127.*, *.example.com (a * inside a host stays within one part between dots). A navigation that breaks this is blocked, and the tab keeps its page, but only in tabs you open \
             (new_tab): in a tab the user opened, a link or redirect can still lead there, and the tab stays on that page; \
             do not try to get around it.\n"
        ),
        "{attached}"
    );

    server.exec.enabled = false;
    let text = server.get_info().instructions.unwrap();
    assert!(!text.contains("browser_exec") && !text.contains("browser_use_agent"));
    let (blocks, failed) = run(&server, "print(1)").await;
    assert!(failed);
    assert_eq!(
        blocks,
        ["browser_exec is turned off on this server (BROWSER_USE_DISABLE_EXEC)."]
    );
    // The agent runs Python of its own. Neither is offered, and a client that asks anyway is told.
    let listed: Vec<_> = crate::low_level_tools()
        .into_iter()
        .filter(|tool| server.exec.lists(tool))
        .map(|tool| tool.name)
        .collect();
    assert_eq!(
        listed.len(),
        crate::low_level_tools().len() - 2,
        "{listed:?}"
    );
    assert!(!listed.contains(&"browser_exec".into()));
    assert!(!listed.contains(&"retry_with_browser_use_agent".into()));
    let request = CallToolRequestParams::new("retry_with_browser_use_agent")
        .with_arguments(json!({ "task": "t" }).as_object().unwrap().clone());
    let (blocks, failed) = shown(&server.call_browser_tool(request).await.unwrap());
    assert!(
        failed && blocks[0].contains("BROWSER_USE_DISABLE_EXEC"),
        "{blocks:?}"
    );
}

#[tokio::test]
async fn replies_are_blocks_with_the_output_first() {
    let mut server = server(LONG);
    assert_eq!(
        run(&server, "import time; print('ok')").await,
        (vec!["ok\n".into()], false)
    );
    server.exec.budget = Duration::from_millis(400);
    assert_eq!(
        run(&server, "x = 1").await,
        (vec!["(no output)".into()], false)
    );
    let nothing =
        "Nothing is running: every earlier browser_exec has ended and returned all of its output.";
    assert_eq!(run(&server, "").await, (vec![nothing.into()], false));
    for arguments in [json!({ "code": 5 }), json!({})] {
        let result = shown(&exec(&server, arguments).await);
        assert_eq!(
            result,
            (vec!["Error: 'code' must be a string".into()], true)
        );
    }

    let (blocks, failed) = run(
        &server,
        "print('a', flush=True); time.sleep(1); print('b'); 1/0",
    )
    .await;
    assert!(!failed);
    assert_eq!(blocks[0], "a\n");
    assert!(
        blocks[1].starts_with("Still running after 0 s, so this reply comes before"),
        "{blocks:?}"
    );
    let (blocks, failed) = run(&server, "print('new')").await;
    assert_eq!(
        blocks,
        ["new\n", "[earlier browser_exec still running (0 s)]"]
    );
    assert!(!failed);
    tokio::time::sleep(Duration::from_millis(700)).await;
    let (blocks, failed) = run(&server, "").await;
    assert_eq!(blocks.len(), 1);
    assert!(
        blocks[0].starts_with("[earlier browser_exec failed after 1 s]\nb\nTraceback"),
        "{blocks:?}"
    );
    assert!(failed);
}

#[tokio::test]
async fn cells_and_agent_runs_exclude_each_other() {
    let mut server = server(Duration::from_millis(300));
    let agent = |server: BrowserUseMcpServer| async move {
        let request = CallToolRequestParams::new("retry_with_browser_use_agent")
            .with_arguments(json!({ "task": "t" }).as_object().unwrap().clone());
        shown(&server.call_browser_tool(request).await.unwrap())
    };
    run(&server, "import time; time.sleep(30)").await;
    let (blocks, failed) = agent(server.clone()).await;
    assert!(failed);
    assert!(
        blocks[0].starts_with("Not run: browser_exec code is still running"),
        "{blocks:?}"
    );
    let close = CallToolRequestParams::new("browser_close_all");
    let (blocks, _) = shown(&server.call_browser_tool(close).await.unwrap());
    assert_eq!(blocks, ["No active sessions to close"]);
    let free = server.exec.reserve().expect("nothing runs any more");
    let (blocks, failed) = run(&server, "print('ran')").await;
    assert!(failed);
    assert!(
        blocks[0].starts_with("Not run: retry_with_browser_use_agent is driving"),
        "{blocks:?}"
    );
    drop(free);
    server.exec.budget = LONG;
    assert_eq!(run(&server, "print('ran')").await.0[0], "ran\n");
}

/// The interpreter lock is held, so the worker cannot even say what runs.
#[tokio::test]
async fn a_worker_too_busy_to_answer_is_not_called_idle() {
    let server = server(Duration::from_millis(300));
    let code = "import re; re.match('(a+)+$', 'a' * 60 + 'b')";
    run(&server, code).await;
    let (blocks, _) = run(&server, "").await;
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert!(blocks[0].starts_with("Still running after"), "{blocks:?}");
    server.exec.stop().await;
}

/// A client speaking JSON-RPC lines to the real server loop.
pub(crate) struct Client {
    lines: tokio::io::Lines<BufReader<ReadHalf<DuplexStream>>>,
    out: WriteHalf<DuplexStream>,
}

impl Client {
    pub async fn connect(server: BrowserUseMcpServer) -> Self {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move {
            if let Ok(service) = server.serve(tokio::io::split(theirs)).await {
                let _ = service.waiting().await;
            }
        });
        let (read, out) = tokio::io::split(ours);
        let mut client = Self {
            lines: BufReader::new(read).lines(),
            out,
        };
        client.send(json!({"id": 0, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}})).await;
        client.reply(0).await;
        client
            .send(json!({"method": "notifications/initialized"}))
            .await;
        client
    }

    pub async fn send(&mut self, mut message: Value) {
        message["jsonrpc"] = "2.0".into();
        let line = format!("{message}\n");
        self.out.write_all(line.as_bytes()).await.unwrap();
    }

    pub async fn call(&mut self, id: u64, tool: &str, arguments: Value) {
        self.send(json!({"id": id, "method": "tools/call", "params": {"name": tool, "arguments": arguments}})).await;
    }

    pub async fn cancel(&mut self, id: u64) {
        self.send(json!({"method": "notifications/cancelled", "params": {"requestId": id}}))
            .await;
    }

    pub async fn next(&mut self) -> Value {
        let line = self.lines.next_line().await.unwrap();
        serde_json::from_str(&line.expect("server closed")).unwrap()
    }

    pub async fn reply(&mut self, id: u64) -> Value {
        loop {
            let message = self.next().await;
            if message["id"] == id {
                return message["result"].clone();
            }
        }
    }
}

#[tokio::test]
async fn a_cancelled_call_lets_go_and_a_queued_one_never_runs() {
    let mut client = Client::connect(server(LONG)).await;
    let runs = std::env::temp_dir().join(format!("bu-mcp-runs-{}", std::process::id()));
    let _ = std::fs::remove_file(&runs);
    let hung = format!("ran = ['hung']; print('first', flush=True); import time; open({runs:?}, 'w'); time.sleep(3)");
    client
        .call(1, "browser_exec", json!({ "code": hung }))
        .await;
    client
        .call(2, "browser_exec", json!({"code": "ran.append('queued')"}))
        .await;
    let started = async {
        while !runs.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let started = tokio::time::timeout(LONG, started).await;
    started.expect("the cell never ran");
    std::fs::remove_file(runs).unwrap();
    client.cancel(2).await;
    client.cancel(1).await;
    client
        .call(
            3,
            "browser_exec",
            json!({"code": "ran.append('next'); print(ran)"}),
        )
        .await;
    let next = tokio::time::timeout(Duration::from_secs(2), client.reply(3)).await;
    let next = next.expect("the cancelled call still held the lock");
    assert_eq!(next["content"][0]["text"], "['hung', 'next']\n");
    let earlier = next["content"][1]["text"].as_str().unwrap();
    assert!(
        earlier.starts_with("[earlier browser_exec still running (")
            && earlier.ends_with("]\nfirst\n"),
        "{earlier}"
    );
}

/// The run's `allowed_domains` must not outlive it, and the next run must not wait behind it.
#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn a_cancelled_agent_run_stops_and_restores_its_policy() {
    use crate::tests::{EnvGuard, LLM_ENV_LOCK};

    let _env = LLM_ENV_LOCK.lock().await;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", silent.local_addr().unwrap());
    let _guard = EnvGuard::set_many(&[
        ("BROWSER_USE_LLM_BASE_URL", &base),
        ("BROWSER_USE_LLM_API_KEY", "test"),
        ("BROWSER_USE_LLM_API", "openai-chat"),
        ("BROWSER_USE_LLM_MODEL", "test"),
    ]);
    let server = server(Duration::from_secs(20));
    let actor = server.actor.clone();
    let before = actor.get_policy().await.unwrap();
    let mut client = Client::connect(server).await;
    client
        .call(
            1,
            "retry_with_browser_use_agent",
            json!({"task": "t", "allowed_domains": ["example.com"]}),
        )
        .await;
    // Waiting for a model that never answers.
    let (_held, _) = tokio::time::timeout(Duration::from_secs(30), silent.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(actor.policy().allowed_domains, ["example.com"]);
    client
        .call(2, "browser_exec", json!({"code": "print(1)"}))
        .await;
    let refused = client.reply(2).await;
    assert_eq!(refused["isError"], true);

    client.cancel(1).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while actor.policy() != before {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the scoped policy outlived its run");
    client
        .call(3, "browser_exec", json!({"code": "print(1)"}))
        .await;
    assert_eq!(client.reply(3).await["content"][0]["text"], "1\n");
    actor.shutdown().await.unwrap();
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn the_browser_note_is_its_own_last_block_once() {
    let server = server(Duration::from_secs(50));
    let (blocks, failed) = run(&server, "print('url' in page_info())").await;
    assert!(!failed);
    assert_eq!(
        blocks,
        [
            "True\n",
            "Browser: this server's own Chromium on a temp profile, not your Chrome."
        ]
    );
    assert_eq!(
        run(&server, "print('url' in page_info())").await.0,
        ["True\n"]
    );
    server.actor.shutdown().await.unwrap();
}
