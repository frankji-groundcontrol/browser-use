//! What a provider refuses, cuts off or is too busy for does not cost a run its result.

use std::time::Duration;

use bu_llm::LlmApi;
use serde_json::{json, Value};

use crate::{
    prompt::NOT_RUN,
    test_server::{finish, python, Model, Reply},
    tests::{is_delivery_only, options, run, show_image, verdict},
    RunOptions, RunStatus,
};

/// How many thinking blocks a request to Claude brings back.
fn thinking(request: &Value) -> usize {
    let messages = request["messages"].as_array().unwrap();
    messages
        .iter()
        .flat_map(|message| message["content"].as_array().unwrap())
        .filter(|block| block["type"] == "thinking")
        .count()
}

#[tokio::test]
async fn claude_can_deliver_after_the_last_step() {
    let model = Model::claude(vec![python("1"), python("2"), finish("done")]);
    let report = run(&model, options(1)).await;
    assert_eq!(report.final_result, "done", "{report:?}");
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[2].to_string().contains(NOT_RUN));
    assert_eq!(thinking(&requests[2]), 2);
}

#[tokio::test]
async fn claude_goes_on_after_old_screenshots_are_removed() {
    let mut script = vec![python("1")];
    script.extend((0..21).map(|_| show_image()));
    script.extend([python("2"), finish("done")]);
    let model = Model::claude(script);
    let report = run(&model, options(50)).await;
    assert_eq!(report.final_result, "done", "{report:?}");
    let requests = model.requests();
    let sent: Vec<usize> = requests[21..].iter().map(thinking).collect();
    // What it thought before the first screenshot still fits, and so does what it thinks from now on.
    assert_eq!(sent, [21, 2, 3]);
}

#[tokio::test]
async fn claude_goes_on_after_older_turns_are_summarized() {
    let long = |n: usize| python(format!("step = {n} #{}", "x".repeat(70_000)));
    let model = Model::claude(vec![
        long(1),
        long(2),
        long(3),
        Reply::Text("SUMMARY".into()),
        python("4"),
        finish("done"),
    ]);
    let report = run(&model, options(10)).await;
    assert_eq!(report.final_result, "done", "{report:?}");
    let requests = model.requests();
    assert!(requests[4].to_string().contains("SUMMARY"));
    let sent: Vec<usize> = requests.iter().map(thinking).collect();
    assert_eq!(sent, [0, 1, 2, 0, 0, 1]);
}

#[tokio::test]
async fn a_model_that_takes_no_images_goes_on_from_text() {
    let script = || {
        vec![
            python("1"),
            show_image(),
            Reply::Fails(400, "unknown variant `image_url`, expected `text`"),
            show_image(),
            finish("read"),
            Reply::Text(verdict().to_string()),
        ]
    };
    for model in [
        Model::speaking(LlmApi::OpenAiChat, script()),
        Model::claude(script()),
    ] {
        let judged = RunOptions {
            judge: true,
            ..options(10)
        };
        let report = run(&model, judged).await;
        assert_eq!(report.final_result, "read", "{report:?}");
        assert!(report.judgement.is_some());
        let text = report.to_text();
        assert!(
            text.contains("\nNote: the model refused the screenshots"),
            "{text}"
        );
        let requests = model.requests();
        assert_eq!(requests.len(), 6);
        let has_image: Vec<bool> = requests
            .iter()
            .map(|request| {
                let sent = request.to_string();
                sent.contains("data:image") || sent.contains("\"media_type\"")
            })
            .collect();
        assert_eq!(has_image, [false, false, true, false, false, false]);
        assert!(requests[4].to_string().contains("screenshot not shown"));
    }
}

#[tokio::test]
async fn a_busy_provider_near_the_end_is_still_asked_for_the_delivery() {
    // The delivery turn starts at 4 s of 8.
    let short = || RunOptions {
        timeout: Duration::from_secs(8),
        ..options(10)
    };
    let failed = || {
        let error = json!({"code": "server_error", "message": "x"});
        Reply::Raw(json!({"status": "failed", "error": error, "output": []}))
    };
    let deliver = || {
        Reply::Calls(vec![(
            "finish_from_repl",
            json!({"expression": "rows", "success": true}),
        )])
    };
    for busy in [
        vec![Reply::Busy(429)],
        vec![Reply::Busy(503)],
        vec![failed(), failed()],
    ] {
        let mut script = vec![python("rows = '3 rows'")];
        script.extend(busy);
        script.push(deliver());
        let model = Model::new(script);
        let report = run(&model, short()).await;
        assert_eq!(report.status, RunStatus::Completed, "{report:?}");
        assert_eq!(report.final_result, "3 rows");
        assert!(is_delivery_only(model.requests().last().unwrap()));
    }

    let model = Model::new(vec![python("1"), Reply::Busy(429), Reply::Busy(503)]);
    let report = run(&model, short()).await;
    assert_eq!((report.status, report.steps), (RunStatus::Error, 1));
    assert!(report.error.unwrap().contains("HTTP 503"));

    // Long before the end it ends the run at once, and so does what no wait can lift.
    for (options, failure) in [
        (options(10), Reply::Busy(429)),
        (short(), Reply::Fails(400, "no")),
    ] {
        let model = Model::new(vec![python("1"), failure, deliver()]);
        assert_eq!(run(&model, options).await.status, RunStatus::Error);
        assert_eq!(model.requests().len(), 2);
    }
}

#[tokio::test]
async fn a_reply_that_was_cut_off_counts_as_usage() {
    let model = Model::new(vec![
        Reply::Raw(json!({
            "status": "incomplete",
            "incomplete_details": {"reason": "max_output_tokens"},
            "output": [],
            "usage": {"input_tokens": 1000, "output_tokens": 16384},
        })),
        finish("done"),
    ]);
    let report = run(&model, options(10)).await;
    let usage = &report.usage;
    assert_eq!(
        (report.steps, usage.requests, usage.input, usage.output),
        (2, 2, 1010, 16385)
    );
}
