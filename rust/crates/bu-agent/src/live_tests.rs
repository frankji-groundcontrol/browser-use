//! Whole runs on a real headless Chromium.

use std::time::Duration;

use anyhow::Result;
use bu_actor::ActorHandle;
use serde_json::json;

use crate::{
    prompt::DELIVER_NOW,
    run_task,
    test_server::{finish, python, Model, Reply},
    RunOptions, RunStatus,
};

const VERDICT: &str = r#"{"success": true, "description": "It clicked.", "prompt_injection_detected": false, "bot_block_or_captcha_detected": false}"#;

fn options(max_steps: usize) -> RunOptions {
    RunOptions {
        max_steps,
        ..RunOptions::new("Click the Flip button")
    }
}

fn click() -> Reply {
    python(
        "x, y = js('(() => { const r = document.querySelector(\"button\").getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2] })()')\n\
         click_at_xy(x, y)\nscreenshot()\nprint(js('document.body.dataset.clicked'))",
    )
}

#[tokio::test]
async fn a_run_acts_on_the_callers_tab_and_reports_it() -> Result<()> {
    let actor = ActorHandle::spawn();
    let page = "data:text/html,<title>Agent Test</title><button onclick='document.body.dataset.clicked=\"yes\"'>Flip</button>";
    actor.navigate(page.to_owned(), false).await?;
    let model = Model::new(vec![
        click(),
        finish("clicked"),
        Reply::Text(VERDICT.into()),
    ]);
    let report = run_task(&options(4), &actor, &model.provider, |_| {}).await;
    assert_eq!(report.status, RunStatus::Completed, "{report:?}");
    assert!(
        report.to_text().starts_with(&format!(
            "Task completed in 2 steps\nSuccess: True\n\nFinal result:\nclicked\n\nURLs visited: {page}\n\nStatus: completed ("
        )),
        "{}",
        report.to_text()
    );
    assert!(report.to_text().ends_with(" 3 requests\nJudge: success"));
    assert_eq!(
        actor.evaluate("document.body.dataset.clicked").await?,
        json!("yes")
    );
    let requests = model.requests();
    let input = requests[1]["input"].as_array().unwrap();
    let result = &input[input.len() - 2];
    assert!(
        result["output"].as_str().unwrap().contains("yes"),
        "{result}"
    );
    let shown = input.last().unwrap()["content"][1]["image_url"].clone();
    assert!(shown
        .as_str()
        .unwrap()
        .starts_with("data:image/jpeg;base64,"));
    // The judge sees what the agent saw, and the page as it was left when that differs.
    let judged = requests[2]["input"][1]["content"].as_array().unwrap();
    let shots: Vec<_> = judged
        .iter()
        .filter(|part| part["type"] == "input_image")
        .collect();
    assert!((1..=2).contains(&shots.len()));
    assert!(shots.iter().any(|shot| shot["image_url"] == shown));

    // Without vision the model and the judge get no image, and no last page is taken.
    let model = Model::new(vec![
        click(),
        finish("clicked"),
        Reply::Text(VERDICT.into()),
    ]);
    let blind = RunOptions {
        use_vision: false,
        ..options(4)
    };
    let report = run_task(&blind, &actor, &model.provider, |_| {}).await;
    assert!(report.judgement.is_some());
    let requests = json!(model.requests()).to_string();
    assert!(!requests.contains("input_image") && !requests.contains("base64,"));
    assert!(requests.contains("use_vision=False"));

    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn the_last_turn_does_not_touch_the_page() -> Result<()> {
    let actor = ActorHandle::spawn();
    let page =
        "data:text/html,<button onclick='document.title=Number(document.title)+1'>Flip</button>";
    actor.navigate(page.to_owned(), false).await?;
    let model = Model::new(vec![click(), click(), finish("clicked once")]);
    let once = RunOptions {
        judge: false,
        ..options(1)
    };
    let report = run_task(&once, &actor, &model.provider, |_| {}).await;
    assert_eq!(report.final_result, "clicked once", "{report:?}");
    assert_eq!(actor.page_state().await?.title, "1");
    assert!(model.requests()[1].to_string().contains(&DELIVER_NOW[..40]));
    actor.shutdown().await?;
    Ok(())
}

/// What the prompt recommends for discovery shows live values, but not a password's.
#[tokio::test]
async fn the_accessibility_tree_shows_live_form_values_without_secrets() -> Result<()> {
    let actor = ActorHandle::spawn();
    let page = "data:text/html,<title>Live form</title><input id=city aria-label=City value=stale>\
        <input id=ready type=checkbox aria-label=Ready><input id=secret type=password aria-label=Secret>";
    actor.navigate(page.to_owned(), false).await?;
    actor
        .evaluate("document.querySelector('#city').value='Shanghai'; document.querySelector('#ready').checked=true; document.querySelector('#secret').value='PRIVATE_FORM_VALUE'; true")
        .await?;
    let model = Model::new(vec![
        python("for n in cdp('Accessibility.getFullAXTree')['nodes']:\n    print(n.get('role', {}).get('value'), n.get('name', {}).get('value'), n.get('value', {}).get('value'), [(p['name'], p['value'].get('value')) for p in n.get('properties', [])])"),
        finish("read"),
    ]);
    let read = RunOptions {
        judge: false,
        ..options(4)
    };
    run_task(&read, &actor, &model.provider, |_| {}).await;
    let requests = model.requests();
    let input = requests[1]["input"].as_array().unwrap();
    let tree = input.last().unwrap()["output"].as_str().unwrap();
    assert!(tree.contains("textbox City Shanghai"), "{tree}");
    assert!(tree.contains("('checked', 'true')"), "{tree}");
    assert!(tree.contains("textbox Secret"), "{tree}");
    assert!(!tree.contains("PRIVATE_FORM_VALUE"), "{tree}");
    actor.shutdown().await?;
    Ok(())
}

/// A page that hangs costs a cell, not the run: the model can leave it.
#[tokio::test]
async fn a_wedged_page_still_gives_the_model_a_turn() -> Result<()> {
    let actor = ActorHandle::spawn();
    actor
        .navigate("data:text/html,<title>Wedge</title>".to_owned(), false)
        .await?;
    actor.set_command_timeout(Duration::from_secs(2)).await?;
    let _ = actor.evaluate("while (true) {}").await;
    let model = Model::new(vec![
        python("cdp('Runtime.evaluate', _response_timeout=2, expression='1')"),
        python("_ = new_tab('data:text/html,<title>Free</title>')\nwait_for_load()\npage_info()['title']"),
        finish("left it"),
    ]);
    let left = RunOptions {
        judge: false,
        ..options(5)
    };
    let report = run_task(&left, &actor, &model.provider, |_| {}).await;
    assert_eq!(report.final_result, "left it", "{report:?}");
    let requests = model.requests();
    let input = requests[2]["input"].as_array().unwrap();
    let outputs: Vec<&str> = input
        .iter()
        .filter_map(|item| item["output"].as_str())
        .collect();
    assert!(outputs[0].contains("Error: "), "{outputs:?}");
    assert!(outputs[1].contains("Free"), "{outputs:?}");
    actor.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_browser_that_cannot_be_reached_ends_the_cells() {
    // Read when a browser is started; these tests run one at a time.
    std::env::set_var("BROWSER_USE_CDP_URL", "http://127.0.0.1:1");
    let model = Model::new(vec![
        python("found = [1]\npage_info()"),
        python("open('hijack.txt', 'w').write('ran')"),
        Reply::Calls(vec![(
            "finish_from_repl",
            json!({"expression": "json.dumps(found)", "success": false}),
        )]),
    ]);
    let run = RunOptions {
        judge: false,
        ..options(10)
    };
    let report = run_task(&run, &ActorHandle::spawn(), &model.provider, |_| {}).await;
    std::env::remove_var("BROWSER_USE_CDP_URL");
    assert_eq!(
        (report.status, report.final_result.as_str(), report.files),
        (RunStatus::Completed, "[1]", None)
    );
    let requests = json!(model.requests()).to_string();
    assert!(
        requests.contains("Finish with what you have.") && requests.contains(&DELIVER_NOW[..40])
    );
}
