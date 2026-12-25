//! The agent as an MCP tool: its arguments, its report, its progress, and what a run leaves behind.
//! Needs `python3`, no browser.

use std::sync::{Arc, Mutex};

use rmcp::model::{CallToolRequestParams, ErrorCode};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{parse, TOOL};
use crate::{
    exec::tests::Client,
    tests::{EnvGuard, LLM_ENV_LOCK},
    BrowserUseMcpServer,
};

/// Answers chat completions from a script, and keeps the requests.
async fn model(script: Vec<(u16, Value)>) -> (EnvGuard, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    tokio::spawn(async move {
        for (status, body) in script {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            loop {
                stream.read_buf(&mut received).await.unwrap();
                let text = String::from_utf8_lossy(&received).into_owned();
                // The body is one JSON object, so it is complete once it parses.
                let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
                if serde_json::from_str::<Value>(body).is_ok() {
                    recorded.lock().unwrap().push(body.to_owned());
                    break;
                }
            }
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let env = EnvGuard::set_many(&[
        ("BROWSER_USE_LLM_BASE_URL", &base),
        ("BROWSER_USE_LLM_API_KEY", "test-key"),
        ("BROWSER_USE_LLM_API", "openai-chat"),
        ("BROWSER_USE_LLM_MODEL", "test"),
        (
            "BROWSER_USE_ENV_FILE",
            "/nonexistent/browser-use-test-isolation.env",
        ),
    ]);
    (env, requests)
}

fn call(name: &str, arguments: Value) -> (u16, Value) {
    let function = json!({"name": name, "arguments": arguments.to_string()});
    let message = json!({"content": null, "tool_calls": [{"id": "c", "type": "function", "function": function}]});
    (200, json!({"choices": [{"message": message}]}))
}

fn request(arguments: Value) -> CallToolRequestParams {
    CallToolRequestParams::new(TOOL).with_arguments(arguments.as_object().unwrap().clone())
}

#[tokio::test]
async fn arguments_that_cannot_be_meant_are_refused_before_a_browser_starts() {
    let server = BrowserUseMcpServer::new();
    for (arguments, error) in [
        (json!({}), "requires a string task argument"),
        (json!({"task": 5}), "requires a string task argument"),
        (
            json!({"task": " \n"}),
            "task is empty: say what the agent should do",
        ),
        (
            json!({"task": "t", "max_steps": 0}),
            "max_steps must be a whole number >= 1, not 0",
        ),
        (json!({"task": "t", "max_steps": -1}), "not -1"),
        (json!({"task": "t", "max_steps": 1.5}), "not 1.5"),
        (json!({"task": "t", "max_steps": "5"}), "not \"5\""),
        (json!({"task": "t", "max_steps": true}), "not true"),
        (
            json!({"task": "t", "judge": "yes"}),
            "judge must be true or false, not \"yes\"",
        ),
        (
            json!({"task": "t", "judge_context": 1}),
            "judge_context must be a string or null",
        ),
        (
            json!({"task": "t", "allowed_domains": "example.com"}),
            "must be a list of strings",
        ),
        (
            json!({"task": "t", "allowed_domains": ["a.com", 1]}),
            "must be a list of strings",
        ),
        (
            json!({"task": "t", "allowed_domains": ["a.com", " "]}),
            "must not contain an empty pattern",
        ),
    ] {
        let refused = server.call_browser_tool(request(arguments.clone())).await;
        let refused = refused.expect_err(&arguments.to_string());
        assert_eq!(refused.code, ErrorCode::INVALID_PARAMS);
        assert!(refused.message.contains(error), "{}", refused.message);
    }

    let parsed = |arguments: Value| parse(arguments.as_object()).unwrap();
    let plain =
        parsed(json!({"task": "t", "judge_context": "", "allowed_domains": [], "max_steps": null}));
    assert_eq!(
        (plain.run.max_steps, plain.run.judge, plain.run.use_vision),
        (100, true, true)
    );
    assert_eq!(plain.run.timeout.as_secs(), 1700);
    assert_eq!(
        (plain.run.judge_context, plain.allowed_domains),
        (None, None)
    );
    let set = parsed(
        json!({"task": "t", "judge": false, "judge_context": "c", "max_steps": 3, "use_vision": false}),
    );
    assert_eq!(
        (set.run.max_steps, set.run.judge, set.run.use_vision),
        (3, false, false)
    );
    assert_eq!(set.run.judge_context.as_deref(), Some("c"));
    let limited = parsed(json!({"task": "t", "allowed_domains": [" a.com", "*.b.org"]}));
    assert_eq!(limited.allowed_domains.unwrap(), ["a.com", "*.b.org"]);
}

#[tokio::test]
async fn a_run_that_died_is_an_error_with_its_cause_and_what_it_had() {
    let _lock = LLM_ENV_LOCK.lock().await;
    let (_env, requests) = model(vec![
        call(
            "python",
            json!({"code": "_ = checkpoint('r.json', ['a row'], partial=True)"}),
        ),
        (401, json!({"error": {"message": "bad key"}})),
    ])
    .await;
    let server = BrowserUseMcpServer::new();
    let before = server.actor.get_policy().await.unwrap();
    let arguments = json!({"task": "t", "allowed_domains": ["example.com"]});
    let result = server.call_browser_tool(request(arguments)).await.unwrap();
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let text = &result.content[0].as_text().unwrap().text;
    assert!(
        text.starts_with("Task not completed in 1 steps\nSuccess: unknown\n"),
        "{text}"
    );
    for part in [
        "[\"a row\"]",
        "HTTP 401",
        "bad key",
        "\nStatus: error (",
        "\nUsage: ",
    ] {
        assert!(text.contains(part), "{part:?} is not in {text}");
    }
    assert!(!text.contains("Judge:"), "{text}");
    // The run's own domains were in force and told to the model, and are gone after it.
    assert!(requests.lock().unwrap()[0].contains("may only open these domains: example.com."));
    assert_eq!(server.actor.get_policy().await.unwrap(), before);
    if let Some((_, files)) = text.split_once("Files left in: ") {
        std::fs::remove_dir_all(files).unwrap();
    }
}

#[tokio::test]
async fn a_client_that_asks_hears_of_every_step() {
    let _lock = LLM_ENV_LOCK.lock().await;
    let run = || {
        let finish = json!({"result": "done", "success": true});
        vec![
            call("python", json!({"code": "a = 1"})),
            call("python", json!({"code": "1/0"})),
            call("finish", finish),
        ]
    };
    for token in [Some("p1"), None] {
        let (_env, _) = model(run()).await;
        let mut client = Client::connect(BrowserUseMcpServer::new()).await;
        let mut params = json!({"name": TOOL, "arguments": {"task": "t", "judge": false}});
        if let Some(token) = token {
            params["_meta"] = json!({"progressToken": token});
        }
        client
            .send(json!({"id": 1, "method": "tools/call", "params": params}))
            .await;
        let mut heard = Vec::new();
        let result = loop {
            let message = client.next().await;
            if message["id"] == 1 {
                break message["result"].clone();
            }
            assert_eq!(message["method"], "notifications/progress");
            assert_eq!(message["params"]["progressToken"], token.unwrap());
            let shown = message["params"]["message"].as_str().unwrap().to_owned();
            heard.push((message["params"]["progress"].as_f64().unwrap(), shown));
        };
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.starts_with("Task completed in 3 steps\nSuccess: True\n\nFinal result:\ndone\n"),
            "{text}"
        );
        assert_ne!(result["isError"], true);
        let expected = token.map(|_| {
            [
                (1.0, "step 1: a = 1".to_owned()),
                (
                    2.0,
                    "step 2: 1/0 -> ZeroDivisionError: division by zero".to_owned(),
                ),
            ]
        });
        assert_eq!(heard, expected.into_iter().flatten().collect::<Vec<_>>());
    }
}

/// Clients drop a call they hear nothing of, and this one can wait for half an hour.
#[tokio::test]
async fn a_call_that_waits_for_another_run_says_so() {
    let _lock = LLM_ENV_LOCK.lock().await;
    let finish = |result: &str| call("finish", json!({"result": result, "success": true}));
    let sleep = call("python", json!({"code": "import time; time.sleep(2)"}));
    let (_env, _) = model(vec![sleep, finish("first"), finish("second")]).await;
    let mut client = Client::connect(BrowserUseMcpServer::new()).await;
    for id in [1, 2] {
        client
            .send(json!({"id": id, "method": "tools/call", "params": {
                "name": TOOL,
                "arguments": {"task": "t", "judge": false},
                "_meta": {"progressToken": id},
            }}))
            .await;
        // The first has the browser before the second asks for it.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let mut heard = Vec::new();
    loop {
        let message = client.next().await;
        let params = &message["params"];
        heard.push(match message["id"].as_u64() {
            Some(id) => format!("{id} ended"),
            None => format!(
                "{}: {}",
                params["progressToken"],
                params["message"].as_str().unwrap()
            ),
        });
        if message["id"] == 2 {
            break;
        }
    }
    let expected = [
        "2: waiting for another agent run",
        "1: step 1: import time; time.sleep(2)",
        "1 ended",
        "2 ended",
    ];
    heard.retain(|line| line != "2: started");
    assert_eq!(heard, expected);
}

/// A page of another call that sends nothing holds the browser for 20 s.
#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn a_cancelled_run_gives_its_domains_up_at_once_while_the_browser_is_busy() {
    use std::time::Duration;

    let _lock = LLM_ENV_LOCK.lock().await;
    let (_env, _) = model(vec![]).await;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_url = format!("http://{}/", silent.local_addr().unwrap());
    let server = BrowserUseMcpServer::new();
    let base = server.actor.policy();
    server.actor.debug_target(true).await.unwrap();

    let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
    let arguments = json!({"task": "t", "allowed_domains": ["127.0.0.1"]});
    let running = {
        let server = server.clone();
        tokio::spawn(async move {
            let cancelled = async { drop(cancelled.await) };
            server.call_until(request(arguments), None, cancelled).await
        })
    };
    while server.actor.policy() == base {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let actor = server.actor.clone();
    let busy = tokio::spawn(async move { actor.navigate(silent_url, false).await });
    let held = silent.accept().await.unwrap();
    cancel.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(5), running).await;
    let ended = ended.expect("the run hangs").unwrap().unwrap();
    assert_eq!(ended, crate::cancelled_result());
    assert_eq!(server.actor.policy(), base);

    // Commands sent from now on find it restored as well.
    drop((held, silent));
    assert_eq!(server.actor.get_policy().await.unwrap(), base);
    assert!(busy.await.unwrap().is_err());
    server.actor.shutdown().await.unwrap();
}
