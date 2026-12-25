//! The real loop and a real REPL against a scripted model. Needs `python3`, no browser.

use std::time::Duration;

use bu_actor::{ActorHandle, BrowserUrlPolicy};
use bu_llm::LlmApi;
use serde_json::{json, Value};

use crate::{
    prompt::{DELIVER_NOW, NOT_RUN},
    run_task,
    test_server::{finish, python, Model, Reply},
    AgentRunReport, RunOptions, RunStatus,
};

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

pub(crate) fn options(max_steps: usize) -> RunOptions {
    RunOptions {
        max_steps,
        judge: false,
        ..RunOptions::new("the task")
    }
}

pub(crate) async fn run(model: &Model, options: RunOptions) -> AgentRunReport {
    let report = run_task(&options, &ActorHandle::spawn(), &model.provider, |_| {}).await;
    if let Some(files) = &report.files {
        std::fs::remove_dir_all(files).unwrap();
    }
    report
}

/// The results of tool calls in a request, in order.
fn results(request: &Value) -> Vec<&str> {
    let items = request["input"].as_array().unwrap();
    items
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| item["output"].as_str().expect("a text result"))
        .collect()
}

/// The user messages of a request, the task first.
fn told(request: &Value) -> Vec<&str> {
    let items = request["input"].as_array().unwrap();
    items
        .iter()
        .filter(|item| item["role"] == "user")
        .map(|item| item["content"][0]["text"].as_str().unwrap())
        .collect()
}

fn tools(request: &Value) -> Vec<&str> {
    let tools = request["tools"].as_array().unwrap();
    tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

pub(crate) fn is_delivery_only(request: &Value) -> bool {
    request["tool_choice"] == "required" && tools(request) == ["finish_from_repl", "finish"]
}

pub(crate) fn show_image() -> Reply {
    python(format!(
        "print('looked')\nPath('i.png').write_bytes(base64.b64decode('{PNG}'))\n_ = show_image('i.png')"
    ))
}

#[tokio::test]
async fn cells_share_a_namespace_and_a_value_is_delivered_without_rewriting_it() {
    let model = Model::new(vec![
        python("rows = [{'price': 41}]"),
        python("\nrows[0]['price'] += 1\nrows"),
        Reply::Calls(vec![(
            "finish_from_repl",
            json!({"expression": "json.dumps(rows)", "success": true}),
        )]),
    ]);
    let mut steps = Vec::new();
    let actor = ActorHandle::spawn();
    let on_step = |step: &str| steps.push(step.to_owned());
    let report = run_task(&options(10), &actor, &model.provider, on_step).await;
    assert_eq!(report.status, RunStatus::Completed, "{report:?}");
    assert_eq!(report.final_result, r#"[{"price": 42}]"#);
    assert_eq!((report.success, report.steps), (Some(true), 3));
    assert_eq!(
        steps,
        [
            "step 1: rows = [{'price': 41}]",
            "step 2: rows[0]['price'] += 1"
        ]
    );
    assert_eq!(report.files, None, "nothing was left behind");
    let usage = &report.usage;
    assert_eq!(
        (usage.input, usage.cache_read, usage.output, usage.requests),
        (30, 12, 3, 3)
    );

    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        tools(&requests[0]),
        ["python", "finish_from_repl", "finish"]
    );
    assert_eq!(requests[0].get("tool_choice"), None);
    assert_eq!(told(&requests[0]), ["the task"]);
    assert_eq!(results(&requests[1]), ["(no output)"]);
    assert_eq!(results(&requests[2]), ["(no output)", "[{'price': 42}]\n"]);
    // Each request repeats the one before it, so the provider's prompt cache holds.
    let input = |n: usize| requests[n]["input"].as_array().unwrap().clone();
    assert!(input(1).starts_with(&input(0)) && input(2).starts_with(&input(1)));
}

#[tokio::test]
async fn calls_of_one_reply_run_in_order_up_to_the_delivery() {
    let model = Model::new(vec![Reply::Calls(vec![
        (
            "python",
            json!({"code": "import time; time.sleep(0.2); a = 1"}),
        ),
        ("python", json!({"code": "b = a + 1"})),
        ("finish_from_repl", json!({"expression": "str(a + b)"})),
    ])]);
    let report = run(&model, options(10)).await;
    assert_eq!(report.final_result, "3", "{report:?}");
    assert_eq!(report.success, None, "no verdict is not a success");
    assert!(report
        .to_text()
        .starts_with("Task completed in 1 steps\nSuccess: unknown\n"));
}

#[tokio::test]
async fn a_delivery_with_calls_after_it_is_not_taken() {
    let stub = ("finish", json!({"result": "stub", "success": false}));
    let model = Model::new(vec![
        Reply::Calls(vec![
            stub.clone(),
            ("python", json!({"code": "x = 'all of it'; print('ran')"})),
        ]),
        Reply::Calls(vec![
            (
                "finish_from_repl",
                json!({"expression": "x", "success": true}),
            ),
            stub,
        ]),
    ]);
    let report = run(&model, options(10)).await;
    // Refused in one turn only: a model that insists gets its first delivery taken.
    assert_eq!(
        (report.final_result.as_str(), report.success),
        ("all of it", Some(true))
    );
    let requests = model.requests();
    let results = results(&requests[1]);
    assert!(
        results[0].starts_with("Not delivered: python came in the same response as this finish,"),
        "{results:?}"
    );
    assert_eq!(results[1], "ran\n");
}

#[tokio::test]
async fn max_steps_turns_act_and_one_more_only_delivers() {
    for max_steps in [1, 3] {
        let mut script: Vec<_> = (0..max_steps)
            .map(|n| python(format!("print({n})")))
            .collect();
        script.push(finish("done"));
        let model = Model::new(script);
        let report = run(&model, options(max_steps)).await;
        assert_eq!(report.status, RunStatus::Completed, "{report:?}");
        assert_eq!(report.final_result, "done");
        let requests = model.requests();
        assert_eq!(requests.len(), max_steps + 1);
        let last = requests.last().unwrap();
        assert_eq!(results(last).len(), max_steps, "every step ran its cell");
        assert_eq!(told(last), ["the task", DELIVER_NOW]);
        assert!(is_delivery_only(last) && !is_delivery_only(&requests[max_steps - 1]));
    }
}

#[tokio::test]
async fn a_cell_on_the_delivery_turn_does_not_run_and_one_repair_follows() {
    let write = || {
        Reply::Calls(vec![
            ("python", json!({"code": "open('ran.txt', 'w').write('x')"})),
            ("python", json!({})),
        ])
    };
    let model = Model::new(vec![python("1"), write(), finish("...")]);
    let actor = ActorHandle::spawn();
    let report = run_task(&options(1), &actor, &model.provider, |_| {}).await;
    // On the last request there is no turn left for a repair, so even a placeholder is taken.
    assert_eq!(
        (report.status, report.final_result.as_str()),
        (RunStatus::Completed, "...")
    );
    assert_eq!(report.files, None, "ran.txt was written");
    assert_eq!(results(&model.requests()[2])[1..], [NOT_RUN, NOT_RUN]);

    let model = Model::new(vec![
        Reply::Says("I found 3 rows.", "python", json!({"code": "1"})),
        write(),
        write(),
    ]);
    let report = run(&model, options(1)).await;
    assert_eq!(report.status, RunStatus::MaxSteps);
    assert_eq!((report.success, report.final_result.as_str()), (None, ""));
    assert_eq!(report.partial_result, "I found 3 rows.");
    assert_eq!(model.requests().len(), 3, "nothing follows the repair");
}

#[tokio::test]
async fn an_empty_or_unfounded_delivery_is_sent_back_once_and_files_are_kept() {
    for stub in ["...", "Saved: [leads](leads.csv)", "See `leads.csv`"] {
        let model = Model::new(vec![finish(stub), finish(stub)]);
        let report = run(&model, options(10)).await;
        assert_eq!(report.final_result, stub, "the same again is accepted");
        let requests = model.requests();
        let refusal = results(&requests[1])[0];
        assert!(
            refusal.contains("placeholder")
                || refusal.contains("do not exist in the workspace: leads.csv"),
            "{refusal}"
        );
    }
    // The agent's own screenshots go with the run, unless the answer points to one.
    let shoot =
        || python("d = Path('screenshots'); d.mkdir(); (d / '0.jpg').write_text('x'); os.getcwd()");
    for (answer, kept) in [("done", false), ("See `screenshots/0.jpg`", true)] {
        let model = Model::new(vec![shoot(), finish(answer)]);
        let actor = ActorHandle::spawn();
        let report = run_task(&options(10), &actor, &model.provider, |_| {}).await;
        assert_eq!(report.final_result, answer);
        let workspace = results(&model.requests()[1])[0].trim().to_owned();
        assert_eq!(report.files, kept.then(|| workspace.clone().into()));
        assert_eq!(std::path::Path::new(&workspace).exists(), kept);
        if kept {
            std::fs::remove_dir_all(workspace).unwrap();
        }
    }

    let model = Model::new(vec![
        Reply::Calls(vec![("finish_from_repl", json!({"expression": "[]"}))]),
        python("_ = Path('leads.csv').write_text('a')"),
        finish("Saved: [leads](leads.csv)"),
    ]);
    let actor = ActorHandle::spawn();
    let report = run_task(&options(10), &actor, &model.provider, |_| {}).await;
    assert_eq!(report.final_result, "Saved: [leads](leads.csv)");
    // The caller is told where the file is.
    let files = report.files.clone().expect("a file was left");
    assert_eq!(
        std::fs::read_to_string(files.join("leads.csv")).unwrap(),
        "a"
    );
    assert!(report
        .to_text()
        .contains(&format!("\nFiles left in: {}", files.display())));
    std::fs::remove_dir_all(files).unwrap();
}

#[tokio::test]
async fn a_text_reply_is_the_answer_but_a_tool_call_written_as_text_is_not() {
    let model = Model::new(vec![python("1"), Reply::Text("I found 3 rows.".into())]);
    let report = run(&model, options(10)).await;
    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(
        (report.final_result.as_str(), report.success),
        ("I found 3 rows.", None)
    );
    assert_eq!(model.requests().len(), 2);

    let markup = r#"<tool_call>{"name": "finish", "arguments": {}}</tool_call>"#;
    let model = Model::new(vec![Reply::Text(markup.into()), finish("the answer")]);
    let report = run(&model, options(10)).await;
    assert_eq!(report.final_result, "the answer");
    let requests = model.requests();
    let repair = *told(&requests[1]).last().unwrap();
    assert!(
        repair.starts_with("That reply wrote a tool call as text; it was not run.")
            && repair.ends_with(markup),
        "{repair}"
    );
    assert!(is_delivery_only(&requests[1]));
}

#[tokio::test]
async fn bad_calls_and_failed_cells_do_not_end_a_run() {
    let made_up = || Reply::Calls(vec![("code", json!({"src": "1"}))]);
    let model = Model::new(vec![
        made_up(),
        Reply::Calls(vec![("python", json!({"cmd": "1"}))]),
        python("kept = 1"),
        // Failed cells are the model's to fix, however many follow each other.
        python("1/0"),
        python("missing"),
        python("raise SystemExit"),
        python("import"),
        Reply::Calls(vec![("finish_from_repl", json!({"expression": "gone"}))]),
        Reply::Calls(vec![("finish", json!({"result": ["a list"]}))]),
        Reply::Calls(vec![("finish", json!({"result": "x", "success": "maybe"}))]),
        made_up(),
        Reply::Text(String::new()),
        python("kept"),
        Reply::Raw(json!({
            "status": "incomplete",
            "incomplete_details": {"reason": "max_output_tokens"},
            "output": [{"type": "function_call", "call_id": "c", "name": "python", "arguments": "{\"code\": \"kept = 2"}],
        })),
        Reply::Raw(json!({
            "status": "completed",
            "output": [{"type": "function_call", "call_id": "c", "name": "python", "arguments": "{\"code\": "}],
        })),
        Reply::Calls(vec![(
            "finish_from_repl",
            json!({"expression": "f'kept {kept}'", "success": true}),
        )]),
    ]);
    let report = run(&model, options(20)).await;
    assert_eq!(report.status, RunStatus::Completed, "{report:?}");
    assert_eq!((report.final_result.as_str(), report.steps), ("kept 1", 16));
    assert_eq!(report.error, None, "what it recovered from is not listed");
    let requests = model.requests();
    let results = results(requests.last().unwrap());
    for (at, expected) in [
        (
            0,
            "Unknown tool name: 'code'. Available tools: python, finish_from_repl, finish.",
        ),
        (1, "Not run: python needs `code`"),
        (3, "Error: Traceback"),
        (7, "Expression failed: Error: Traceback"),
        (8, "Not delivered: finish needs `result`, a string."),
        (
            9,
            "Not delivered: success must be true or false, not \"maybe\".",
        ),
    ] {
        assert!(results[at].starts_with(expected), "{at}: {}", results[at]);
    }
    assert!(results[3].contains("ZeroDivisionError"));
    let told = told(requests.last().unwrap());
    for (at, expected) in [
        (1, "Your last reply was empty."),
        (2, "Your last reply was cut off at the output limit"),
        (
            3,
            "Your last reply was not used: the arguments of tool call python are not JSON",
        ),
    ] {
        assert!(told[at].starts_with(expected), "{at}: {}", told[at]);
    }
}

#[tokio::test]
async fn three_unusable_turns_in_a_row_get_a_delivery_turn_and_an_error() {
    let model = Model::new(vec![
        python("1"),
        Reply::Text(String::new()),
        Reply::Calls(vec![("code", json!({}))]),
        Reply::Text(" ".into()),
        finish("what I have"),
    ]);
    let report = run(&model, options(20)).await;
    assert_eq!(report.status, RunStatus::Error);
    assert_eq!(
        report.error.as_deref(),
        Some("3 model turns in a row were unusable; the last: the reply was empty")
    );
    assert_eq!(report.partial_result, "what I have");
    let requests = model.requests();
    assert_eq!(requests.len(), 5);
    assert!(is_delivery_only(&requests[4]));
}

#[tokio::test]
async fn a_provider_failure_ends_the_run_with_its_cause_and_what_was_found() {
    let found = |code: &str| Reply::Says("I found 3 rows.", "python", json!({"code": code}));
    let model = Model::new(vec![found("1"), Reply::Fails(401, "bad key")]);
    let judged = RunOptions {
        judge: true,
        ..options(10)
    };
    let report = run(&model, judged).await;
    assert_eq!(report.status, RunStatus::Error);
    let error = report.error.as_deref().unwrap();
    assert!(
        error.contains("HTTP 401") && error.contains("bad key"),
        "{error}"
    );
    assert_eq!((report.steps, report.success), (1, None));
    assert_eq!(report.partial_result, "I found 3 rows.");
    assert_eq!(
        model.requests().len(),
        2,
        "the broken endpoint was asked again"
    );

    // What was saved on purpose counts before what was said.
    let model = Model::new(vec![
        found("_ = checkpoint('r.json', {'rows': 3}, partial=True)"),
        Reply::Fails(400, "no"),
    ]);
    assert_eq!(
        run(&model, options(10)).await.partial_result,
        r#"{"rows":3}"#
    );
}

#[tokio::test]
async fn an_unreachable_endpoint_is_named_by_its_cause() {
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let provider = bu_llm::LlmClient::new(bu_llm::LlmConfig {
        api_key: "test-key".into(),
        base_url: format!("http://{closed}"),
        model: "m".into(),
        api: LlmApi::OpenAiChat,
        temperature: None,
        max_tokens: None,
        reasoning_effort: None,
    });
    let options = RunOptions {
        timeout: Duration::from_secs(4),
        ..options(10)
    };
    let actor = ActorHandle::spawn();
    let report = run_task(&options, &actor, &provider.unwrap().into(), |_| {}).await;
    assert_eq!((report.status, report.steps), (RunStatus::Error, 0));
    let error = report.error.unwrap().to_lowercase();
    assert!(error.contains("refused"), "{error}");
}

#[tokio::test]
async fn time_runs_out_for_cells_first_and_leaves_a_turn_to_deliver() {
    // The delivery turn starts at 3 s of 6.
    let options = RunOptions {
        timeout: Duration::from_secs(6),
        ..options(10)
    };
    let model = Model::new(vec![
        Reply::Calls(vec![
            ("python", json!({"code": "import time; time.sleep(30)"})),
            ("python", json!({"code": "print('late')"})),
        ]),
        finish("ran out of time"),
    ]);
    let report = run(&model, options.clone()).await;
    assert_eq!(report.status, RunStatus::Completed, "{report:?}");
    assert_eq!(report.final_result, "ran out of time");
    assert!((2.9..6.0).contains(&report.seconds), "{}", report.seconds);
    let requests = model.requests();
    let results = results(&requests[1]);
    assert!(results[0].contains("timed out"), "{results:?}");
    assert!(results[1].starts_with("Not run: the time budget is spent."));
    assert!(is_delivery_only(&requests[1]));

    // So does a model that takes a request and never answers.
    let model = Model::new(vec![python("1"), Reply::Silence, finish("delivered")]);
    let report = run(&model, options).await;
    assert_eq!(report.final_result, "delivered", "{report:?}");
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert!(is_delivery_only(&requests[2]));
    let told = told(&requests[2]);
    assert!(
        told[1].starts_with("The model request got no answer within "),
        "{told:?}"
    );
    assert_eq!(told[2], DELIVER_NOW);
}

/// The request that the delivery turn cuts short does not make a third unusable reply.
#[tokio::test]
async fn running_out_of_time_is_not_counted_against_the_model() {
    let empty = || Reply::Text(String::new());
    let model = Model::new(vec![empty(), empty(), Reply::Silence, finish("delivered")]);
    let options = RunOptions {
        timeout: Duration::from_secs(4),
        ..options(10)
    };
    let report = run(&model, options).await;
    assert_eq!(
        (report.status, report.final_result.as_str()),
        (RunStatus::Completed, "delivered"),
        "{:?}",
        report.error
    );
}

#[tokio::test]
async fn a_run_cut_off_by_its_end_returns_the_partial_checkpoint() {
    let model = Model::new(vec![
        python("_ = checkpoint('out.json', {'rows': 3}, partial=True)"),
        Reply::Silence,
        Reply::Silence,
    ]);
    let options = RunOptions {
        timeout: Duration::from_secs(4),
        judge: false,
        ..RunOptions::new("t")
    };
    let report = run(&model, options).await;
    assert_eq!((report.status, report.error), (RunStatus::Timeout, None));
    assert_eq!(report.partial_result, r#"{"rows":3}"#);
    assert!(report.seconds < 5.0, "{}", report.seconds);
}

#[tokio::test]
async fn a_model_that_refuses_a_forced_choice_is_asked_without_it() {
    let model = Model::new(vec![
        python("1"),
        Reply::Fails(400, "tool_choice is not supported while thinking"),
        python("2"),
        finish("done"),
    ]);
    let report = run(&model, options(1)).await;
    assert_eq!(report.final_result, "done", "{report:?}");
    let requests = model.requests();
    assert_eq!(requests.len(), 4);
    for (n, choice) in [(1, json!("required")), (2, Value::Null), (3, Value::Null)] {
        assert_eq!(tools(&requests[n]), ["finish_from_repl", "finish"], "{n}");
        assert_eq!(requests[n]["tool_choice"], choice, "{n}");
    }
}

#[tokio::test]
async fn a_long_history_is_replaced_by_a_checkpoint() {
    let long = |n: usize| python(format!("step = {n} #{}", "x".repeat(70_000)));
    let model = Model::new(vec![
        long(1),
        long(2),
        long(3),
        Reply::Fails(400, "summarizer down"),
        python("short = 4"),
        Reply::Text("SUMMARY".into()),
        python("p = next(Path('context').iterdir())\nd = json.loads(p.read_text())\nprint(p.resolve(), d['summary'], d['messages'][0], oct(p.stat().st_mode & 0o777))"),
        Reply::Calls(vec![(
            "finish_from_repl",
            json!({"expression": "str(step)"}),
        )]),
    ]);
    let report = run(&model, options(10)).await;
    assert_eq!(report.final_result, "3", "{report:?}");
    assert_eq!(
        (report.steps, report.usage.requests),
        (6, 7),
        "the summary counts as usage"
    );

    let requests = model.requests();
    let sent = |n: usize| requests[n].to_string();
    // A failed summary keeps the history, and the next request tries again.
    assert!(requests[3].get("tools").is_none() && requests[5].get("tools").is_none());
    assert_eq!(requests[3]["reasoning"]["effort"], "low");
    assert!(sent(4).contains("step = 1 #") && sent(4).contains("step = 3 #"));
    assert!(sent(5).contains("step = 1 #") && !sent(5).contains("step = 3 #"));

    let input = requests[6]["input"].as_array().unwrap();
    let checkpoint = input[1]["content"][0]["text"].as_str().unwrap();
    assert!(checkpoint.starts_with("Conversation checkpoint:"));
    assert!(checkpoint.contains("\"SUMMARY\"") && checkpoint.contains("[\"the task\"]"));
    // The last two turns follow it whole, each call with its result.
    let kinds: Vec<_> = input[2..]
        .iter()
        .map(|item| item["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "message",
            "function_call",
            "function_call_output",
            "message",
            "function_call",
            "function_call_output"
        ]
    );

    // The model can read what the summary left out.
    let path = checkpoint
        .lines()
        .find_map(|line| line.strip_prefix("Evidence archive (JSON path): "));
    let path: String = serde_json::from_str(path.unwrap()).unwrap();
    assert_eq!(
        *results(&requests[7]).last().unwrap(),
        format!("{path} SUMMARY {{'content': 'the task', 'role': 'user'}} 0o600\n")
    );
}

#[tokio::test]
async fn a_summary_that_was_cut_off_is_not_used_but_counts_as_usage() {
    let long = |n: usize| python(format!("print({n}) #{}", "x".repeat(70_000)));
    let model = Model::new(vec![
        long(1),
        long(2),
        long(3),
        Reply::Raw(json!({
            "status": "incomplete",
            "incomplete_details": {"reason": "max_output_tokens"},
            "output": [{"type": "message", "content": [{"type": "output_text", "text": "HALF A SUMM"}]}],
            "usage": {"input_tokens": 1000, "output_tokens": 16384},
        })),
        python("4"),
        Reply::Text("SUMMARY".into()),
        finish("done"),
    ]);
    let report = run(&model, options(10)).await;
    assert_eq!(report.final_result, "done", "{report:?}");
    let requests = model.requests();
    let sent = |n: usize| requests[n].to_string();
    assert!(sent(4).contains("print(1) #") && !sent(4).contains("HALF A SUMM"));
    assert!(sent(5).contains("print(1) #") && requests[5].get("tools").is_none());
    assert!(sent(6).contains("SUMMARY") && !sent(6).contains("print(1) #"));
    let usage = &report.usage;
    assert_eq!(
        (report.steps, usage.requests, usage.input, usage.output),
        (5, 7, 1060, 16390)
    );
}

#[tokio::test]
async fn a_request_over_the_context_window_is_compacted_and_sent_once_more() {
    let over = || Reply::Fails(400, "prompt is too long: 210000 tokens > 200000 maximum");
    let cell = |n: usize| python(format!("print({n}) #{}", "x".repeat(5_000)));
    let start = || {
        vec![
            cell(1),
            cell(2),
            cell(3),
            over(),
            Reply::Text("SUMMARY".into()),
        ]
    };

    let mut script = start();
    script.push(finish("done"));
    let model = Model::new(script);
    let report = run(&model, options(10)).await;
    assert_eq!(report.final_result, "done", "{report:?}");
    let requests = model.requests();
    assert_eq!(requests.len(), 6);
    assert!(requests[5].to_string().len() < requests[3].to_string().len());

    let mut script = start();
    script.push(over());
    let model = Model::new(script);
    let report = run(&model, options(10)).await;
    assert_eq!(report.status, RunStatus::Error);
    assert!(report.error.unwrap().contains("prompt is too long"));
    assert_eq!(model.requests().len(), 6);

    // Nothing to summarize yet: the same request again would meet the same answer.
    let model = Model::new(vec![cell(1), over()]);
    assert_eq!(run(&model, options(10)).await.status, RunStatus::Error);
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test]
async fn images_follow_the_tool_results_on_every_wire_format() {
    for api in [
        LlmApi::OpenAiResponses,
        LlmApi::OpenAiChat,
        LlmApi::AnthropicMessages,
    ] {
        let model = Model::speaking(api, vec![show_image(), finish("seen")]);
        let actor = ActorHandle::spawn();
        let report = run_task(&options(10), &actor, &model.provider, |_| {}).await;
        assert_eq!(report.final_result, "seen", "{api:?}: {report:?}");
        std::fs::remove_dir_all(report.files.unwrap()).unwrap();
        let request = &model.requests()[1];
        let last = |key: &str| request[key].as_array().unwrap().last().unwrap().clone();
        let image = format!("data:image/png;base64,{PNG}");
        match api {
            LlmApi::OpenAiChat => {
                let messages = request["messages"].as_array().unwrap();
                let result = &messages[messages.len() - 2];
                assert_eq!(
                    (&result["role"], &result["content"]),
                    (&json!("tool"), &json!("looked\n"))
                );
                assert_eq!(last("messages")["role"], "user");
                assert_eq!(last("messages")["content"][1]["image_url"]["url"], image);
            }
            LlmApi::AnthropicMessages => {
                // One user turn: Anthropic wants the results first in it.
                let content = last("messages")["content"].clone();
                assert_eq!(content[0]["type"], "tool_result");
                assert_eq!(
                    content[2]["source"],
                    json!({"type": "base64", "media_type": "image/png", "data": PNG})
                );
            }
            _ => {
                assert_eq!(results(request), ["looked\n"]);
                assert_eq!(last("input")["content"][1]["image_url"], image);
            }
        }
    }
}

pub(crate) fn verdict() -> Value {
    json!({
        "success": false,
        "failure_reason": "The price is missing.",
        "description": "It looked.",
        "prompt_injection_detected": false,
        "bot_block_or_captcha_detected": false,
        "gotchas": ["The page needs a login."],
    })
}

#[tokio::test]
async fn without_vision_no_request_holds_an_image() {
    let model = Model::new(vec![
        show_image(),
        finish("read"),
        Reply::Text(verdict().to_string()),
    ]);
    let options = RunOptions {
        use_vision: false,
        judge: true,
        ..options(10)
    };
    let report = run(&model, options).await;
    assert!(report.judgement.is_some(), "{report:?}");
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert!(!json!(requests).to_string().contains("input_image"));
    assert_eq!(
        results(&requests[1]),
        ["looked\n\n(screenshot not shown: use_vision=False; read the page as text)"]
    );
}

#[tokio::test]
async fn a_run_is_judged_once_by_its_own_model() {
    let judged = || RunOptions {
        judge: true,
        judge_context: Some("the price is 10".into()),
        ..options(10)
    };
    let model = Model::new(vec![
        show_image(),
        finish("done"),
        Reply::Text(format!("```json\n{}\n```", verdict())),
    ]);
    let report = run(&model, judged()).await;
    let judgement = report.judgement.as_ref().expect("a judgement");
    assert!(!judgement.success);
    assert_eq!(
        report.success,
        Some(true),
        "the agent's verdict stays its own"
    );
    assert_eq!(
        (report.steps, report.usage.requests, report.usage.input),
        (2, 3, 30)
    );
    assert!(report
        .to_text()
        .ends_with("\nJudge: failure: The price is missing.\n  gotcha: The page needs a login."));

    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    let judge = &requests[2];
    assert_eq!(
        (judge.get("tools"), &judge["reasoning"]["effort"]),
        (None, &json!("low"))
    );
    let content = &judge["input"][1]["content"];
    let text = content[0]["text"].as_str().unwrap();
    assert!(text.starts_with(
        "<task>\nthe task\n</task>\n\n<judge_context>\nthe price is 10\n</judge_context>\n\n<agent_trace>\n{"
    ));
    assert!(text.ends_with(
        "<final_result>\nstatus: completed\nsuccess reported by the agent: True\ndone\n</final_result>"
    ));
    assert!(
        text.contains("show_image") && !text.contains("base64,"),
        "{text}"
    );
    assert_eq!(content[1]["text"], "Screenshot 1 of 1, oldest first.");
    assert_eq!(content[2]["type"], "input_image");

    // A model that takes no images judges the text; its other failures are not repeated.
    let model = Model::new(vec![
        show_image(),
        finish("done"),
        Reply::Fails(400, "image input is not supported"),
        Reply::Text(verdict().to_string()),
    ]);
    assert!(run(&model, judged()).await.judgement.is_some());
    let requests = model.requests();
    assert!(!requests[3].to_string().contains("input_image"));

    for (failure, counted, why) in [
        (
            Reply::Text(r#"{"success": "maybe"}"#.into()),
            2,
            "the model gave no usable answer",
        ),
        (
            Reply::Fails(400, "no such model"),
            1,
            "the model request failed with HTTP 400",
        ),
    ] {
        let model = Model::new(vec![finish("done"), failure]);
        let report = run(&model, judged()).await;
        assert!(report.to_text().ends_with(&format!(
            "\nJudge: no verdict: {why}. Check the result yourself."
        )));
        assert_eq!(
            (report.status, report.judgement),
            (RunStatus::Completed, None)
        );
        assert_eq!(report.final_result, "done");
        assert_eq!(
            report.usage.requests, counted,
            "also an unusable judge costs"
        );
        assert_eq!(model.requests().len(), 2);
    }

    let model = Model::new(vec![finish("done")]);
    run(&model, options(10)).await;
    assert_eq!(model.requests().len(), 1, "judge = false asks nothing");
}

#[tokio::test]
async fn the_model_is_told_its_workspace_and_the_domain_rules() {
    let model = Model::new(vec![python("os.getcwd()"), finish("done"), finish("done")]);
    let actor = ActorHandle::spawn();
    let policy = BrowserUrlPolicy {
        allowed_domains: vec!["example.com".into()],
        ..Default::default()
    };
    actor.set_policy(policy).await.unwrap();
    run_task(&options(10), &actor, &model.provider, |_| {}).await;
    let requests = model.requests();
    let system = requests[0]["input"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(system.ends_with(
        "The browser may only open these domains: example.com. Other pages are reset to about:blank after each step; do not try to get around it."
    ));
    let workspace = results(&requests[1])[0].trim();
    assert!(system.contains(&format!(
        "Workspace directory (JSON string): {}.",
        json!(workspace)
    )));

    run_task(&options(10), &ActorHandle::spawn(), &model.provider, |_| {}).await;
    let requests = model.requests();
    let system = requests[2]["input"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(!system.contains("may only open"));
}

#[tokio::test]
async fn cells_do_not_see_the_model_key() {
    let model = Model::new(vec![
        python(
            "[name for name, value in os.environ.items() if 'LLM' in name or value == 'test-key']",
        ),
        finish("done"),
    ]);
    std::env::set_var("BROWSER_USE_LLM_TEST_ONLY", "test-key");
    run(&model, options(10)).await;
    std::env::remove_var("BROWSER_USE_LLM_TEST_ONLY");
    assert_eq!(results(&model.requests()[1]), ["[]\n"]);
}

#[tokio::test]
async fn a_dropped_run_stops_its_cell() {
    let beat = std::env::temp_dir().join(format!("bu-agent-beat-{}", std::process::id()));
    let model = Model::new(vec![python(format!(
        "while True:\n    open({beat:?}, 'a').write('x'); time.sleep(0.02)"
    ))]);
    let size = || std::fs::metadata(&beat).map_or(0, |file| file.len());
    let (options, actor) = (options(10), ActorHandle::spawn());
    tokio::select! {
        report = run_task(&options, &actor, &model.provider, |_| {}) => panic!("{report:?}"),
        () = async { while size() < 5 { tokio::time::sleep(Duration::from_millis(20)).await } } => {}
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let left = size();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(size(), left, "the cell still runs");
    std::fs::remove_file(beat).unwrap();
}

/// The report that names the directory never comes, so only what the agent saved for the user stays.
#[tokio::test]
async fn a_dropped_run_removes_its_workspace_unless_the_agent_saved_something() {
    let shoot = "Path('screenshots').mkdir(); _ = Path('screenshots/0.jpg').write_text('x')";
    let save = "_ = Path('leads.csv').write_text('a')";
    let sleep = "import time; print('x', flush=True); time.sleep(100)";
    for (last, kept) in [
        (python(shoot), false),
        (python(sleep), false),
        (python(save), true),
    ] {
        let model = Model::new(vec![python("os.getcwd()"), last, Reply::Silence]);
        let (options, actor) = (options(10), ActorHandle::spawn());
        let workspace = || {
            let requests = model.requests();
            Some(std::path::PathBuf::from(
                results(requests.get(1)?)[0].trim(),
            ))
        };
        let there = |name: &str| workspace().is_some_and(|dir| dir.join(name).exists());
        tokio::select! {
            report = run_task(&options, &actor, &model.provider, |_| {}) => panic!("{report:?}"),
            () = async {
                // The second cell runs, or has run and the model is asked for the third.
                while !there("cells/0002.txt") && model.requests().len() < 3 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            } => {}
        }
        let workspace = workspace().unwrap();
        assert_eq!(workspace.exists(), kept, "{}", workspace.display());
        if kept {
            assert!(workspace.join("leads.csv").exists());
            std::fs::remove_dir_all(workspace).unwrap();
        }
    }
}
