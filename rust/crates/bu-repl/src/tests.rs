//! What needs only `python3`: cells, their output, their ends, and the process behind them.

use std::time::{Duration, Instant};

use bu_actor::ActorHandle;
use serde_json::json;

use super::{CellOutcome, Mode, Repl};

const LONG: Duration = Duration::from_secs(30);

fn repl(mode: Mode) -> Repl {
    Repl::new(ActorHandle::spawn(), mode)
}

async fn run(repl: &Repl, code: &str) -> CellOutcome {
    repl.exec(code, LONG).await
}

/// A file that grows while the cell of `heartbeat_code` lives, and that code.
fn heartbeat(name: &str) -> (std::path::PathBuf, String) {
    let path = std::env::temp_dir().join(format!("bu-repl-{name}-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let beat =
        format!("import time\nwhile True:\n    open({path:?}, 'a').write('x'); time.sleep(0.05)");
    let code = format!(
        "import subprocess, sys\nsubprocess.Popen([sys.executable, '-c', {beat:?}])\n{beat}"
    );
    (path, code)
}

/// Returns once the cell runs. A loaded machine can take seconds to start Python.
async fn started(path: &std::path::Path) {
    let beats = async {
        while std::fs::metadata(path).map_or(0, |file| file.len()) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let beats = tokio::time::timeout(LONG, beats).await;
    beats.expect("the cell never ran");
}

async fn assert_stopped(path: &std::path::Path) {
    let size = || std::fs::metadata(path).map_or(0, |file| file.len());
    assert!(size() > 0, "the cell never ran");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = size();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        before,
        size(),
        "something the cell started is still running"
    );
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn names_persist_and_only_printed_text_comes_back() {
    let repl = repl(Mode::Mcp);
    assert_eq!(run(&repl, "x = 41").await.output, "");
    let printed = run(
        &repl,
        "import sys\nprint(x + 1)\nprint('err', file=sys.stderr)",
    )
    .await;
    assert_eq!(printed.output, "42\nerr\n");
    assert!(!printed.failed && !printed.still_running);
    assert!(printed.notices.is_empty() && printed.earlier.is_empty());
    // No echo of a last expression and no top-level await: this is exec(), as upstream's.
    assert_eq!(run(&repl, "x").await.output, "");
    let awaited = run(&repl, "import asyncio\nawait asyncio.sleep(0)").await;
    assert!(awaited.failed && awaited.output.contains("SyntaxError"));
}

#[tokio::test]
async fn failures_show_the_cells_own_frames() {
    let repl = repl(Mode::Mcp);
    let failed = run(&repl, "kept = 1\nprint('before')\n1/0").await;
    assert!(failed.failed);
    assert_eq!(
        failed.output,
        "before\nTraceback (most recent call last):\n  File \"<string>\", line 3, in <module>\nZeroDivisionError: division by zero\n"
    );
    let library = run(&repl, "import json\njson.loads('{')").await.output;
    assert!(library.contains("json/decoder.py"), "{library}");
    assert!(!library.contains("Core helpers"), "{library}");

    let unknown = run(&repl, "click_element(3)").await.output;
    assert!(unknown.contains("File \"<string>\", line 1"), "{unknown}");
    assert!(
        unknown.contains("'click_element' is not defined here"),
        "{unknown}"
    );
    assert!(unknown.contains("Core helpers: new_tab(url)"), "{unknown}");
    assert!(!unknown.contains("worker.py"), "{unknown}");

    let exit = run(&repl, "import sys; sys.exit(0)").await;
    assert!(exit.failed && exit.output.contains("SystemExit: 0"));
    assert_eq!(run(&repl, "print(kept)").await.output, "1\n");
}

#[tokio::test]
async fn code_that_outlives_its_call_reports_its_end_once() {
    let repl = repl(Mode::Mcp);
    run(&repl, "import time").await;
    let short = Duration::from_millis(400);
    let began = Instant::now();
    let slow = "print('a', flush=True); time.sleep(1.2); print('b')";
    let first = repl.exec(slow, short).await;
    assert!(
        began.elapsed() < Duration::from_secs(1),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(first.output, "a\n");
    assert!(first.still_running && !first.failed);
    assert!(repl.is_running());

    // New code runs beside it, and its own result alone decides whether the call failed.
    let beside = run(&repl, "print('new')").await;
    assert_eq!((beside.output.as_str(), beside.failed), ("new\n", false));
    assert_eq!(beside.earlier.len(), 1);
    assert!(beside.earlier[0].still_running && beside.earlier[0].output.is_empty());

    let waited = run(&repl, " \n").await;
    assert_eq!(waited.output, "");
    assert_eq!(waited.earlier.len(), 1);
    assert_eq!(waited.earlier[0].output, "b\n");
    assert!(!waited.earlier[0].still_running && !waited.failed);
    assert!(waited.earlier[0].seconds > 1.0);
    assert_eq!(run(&repl, "").await, CellOutcome::default());
    assert!(!repl.is_running());

    repl.exec("time.sleep(0.6); 1/0", short).await;
    let failed = run(&repl, "").await;
    assert!(failed.failed && failed.earlier[0].failed);
    assert!(failed.earlier[0].output.contains("ZeroDivisionError"));
}

#[tokio::test]
async fn a_call_that_cannot_start_in_time_does_not_run() {
    let repl = repl(Mode::Mcp);
    let _held = repl.0.call.lock().await;
    let marker = std::env::temp_dir().join(format!("bu-repl-busy-{}", std::process::id()));
    let code = format!("open({marker:?}, 'w')");
    let busy = repl.exec(&code, Duration::from_millis(100)).await;
    assert!(busy.failed);
    assert_eq!(
        busy.output,
        "Not run: an earlier browser_exec call still held the browser after 0 s. Call again."
    );
    assert!(!marker.exists());
}

#[tokio::test]
async fn a_cancelled_call_lets_go_and_loses_no_output() {
    let repl = repl(Mode::Mcp);
    run(&repl, "import time; ran = []").await;
    let hung = "ran.append('hung'); print('from the hung cell', flush=True); time.sleep(1)";
    let queued = repl.clone();
    tokio::select! {
        _ = run(&repl, hung) => panic!("the cell should outlive the client"),
        // Queued behind it and cancelled before its turn: never runs.
        _ = async { tokio::time::sleep(Duration::from_millis(100)).await; run(&queued, "ran.append('queued')").await } => panic!(),
        _ = tokio::time::sleep(Duration::from_millis(400)) => {}
    }
    let began = Instant::now();
    let next = run(&repl, "ran.append('next'); print(ran)").await;
    assert!(began.elapsed() < Duration::from_secs(1));
    assert_eq!(next.output, "['hung', 'next']\n");
    assert_eq!(next.earlier[0].output, "from the hung cell\n");
}

#[tokio::test]
async fn a_worker_too_busy_to_answer_loses_no_output() {
    let repl = repl(Mode::Mcp);
    // A backtracking match holds the interpreter lock: find the size that takes about 5 to 10 s.
    let sized = run(&repl, "import re, time\nslow = lambda n: re.match('(a+)+$', 'a' * n + 'b')\nn = 18\nwhile True:\n    began = time.time(); slow(n)\n    if time.time() - began > 0.3: break\n    n += 1").await;
    assert!(!sized.failed, "{}", sized.output);
    let code = "print('before', flush=True); slow(n + 4); print('after')";
    let busy = repl.exec(code, Duration::from_millis(200)).await;
    assert!(busy.still_running && !busy.failed, "{busy:?}");
    assert_eq!(busy.output, "", "the worker could not answer");
    let rest = run(&repl, "").await;
    assert_eq!(rest.earlier[0].output, "before\nafter\n");
}

#[tokio::test]
async fn long_output_is_cut_and_kept_on_disk() {
    let repl = repl(Mode::Mcp);
    let exact = run(&repl, "print('é' * 12_000, end='')").await;
    assert_eq!(exact.output.chars().count(), 12_000);

    let code = "text = 'A\\r\\n' * 600_000 + '\u{1F642} 日本'\nprint(text, end='')";
    let long = run(&repl, code).await;
    let (head, path) = long
        .output
        .split_once("\n[Truncated. Full captured output: ")
        .expect("the cut is announced");
    assert_eq!(head.chars().count(), 12_000);
    let path = path.trim_end_matches(']');
    assert!(path.contains("browser_exec_") && path.ends_with(".txt"));
    let kept = std::fs::read(path).unwrap();
    assert_eq!(kept.len(), 1_800_000 + "\u{1F642} 日本".len());
    assert!(kept.starts_with(b"A\r\nA"));
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    std::fs::remove_file(path).unwrap();

    let code = "for i in range(4000): print('row', i)\nraise ValueError('the real problem')";
    let failed = run(&repl, code).await;
    let (head, rest) = failed
        .output
        .split_once("\n[Truncated. Full captured output: ")
        .expect("the cut is announced");
    assert_eq!(head.chars().count(), 12_000);
    let (path, error) = rest.split_once("]\n").expect("the error follows the path");
    assert!(
        failed.failed
            && error.starts_with("Traceback ")
            && error.ends_with("ValueError: the real problem\n"),
        "{error}"
    );
    std::fs::remove_file(path).unwrap();
    let huge = run(&repl, "raise ValueError('x' * 50_000 + 'end')")
        .await
        .output;
    let (_, rest) = huge.split_once("captured output: ").unwrap();
    let (path, error) = rest.split_once("]\n").unwrap();
    assert!(error.len() < 5_000 && error.ends_with("end\n"), "{error}");
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn exit_leaves_the_next_cells_a_standard_input() {
    let repl = repl(Mode::Mcp);
    assert!(run(&repl, "exit()").await.output.contains("SystemExit"));
    let help = run(&repl, "help(new_tab)").await;
    assert!(
        !help.failed && help.output.contains("Open a tab"),
        "{}",
        help.output
    );
    let input = run(&repl, "input()").await.output;
    assert!(input.contains("EOFError"), "{input}");
}

/// `browser_close_all` forgets the browser under a sweep that is on its way: no tab may count as
/// ours then, or it blanks the tabs of the person whose browser it was.
#[tokio::test]
async fn no_tab_is_ours_while_the_browser_is_unknown() {
    assert!(!crate::host::Host::new(ActorHandle::spawn(), None).own());
}

#[tokio::test]
async fn a_dead_worker_is_named_and_replaced() {
    let repl = repl(Mode::Mcp);
    run(&repl, "x = 1").await;
    let died = run(&repl, "import os; os._exit(3)").await;
    assert!(died.failed);
    assert_eq!(
        died.output,
        "The REPL worker exited. The REPL restarted: Python variables are lost; files, checkpoints and browser state survive."
    );
    let after = run(&repl, "print('x' in globals())").await;
    assert_eq!((after.output.as_str(), after.failed), ("False\n", false));
    assert!(after.notices.is_empty(), "told once: {:?}", after.notices);
}

#[tokio::test]
async fn closing_kills_everything_the_cells_started() {
    let repl = repl(Mode::Mcp);
    let (path, code) = heartbeat("close");
    let running = repl.exec(&code, Duration::from_millis(800)).await;
    assert!(running.still_running, "{running:?}");
    started(&path).await;
    let state = repl.session().as_ref().unwrap().state.path().to_owned();
    repl.close().await;
    assert!(!repl.is_running() && !state.exists());
    assert_stopped(&path).await;
    let told = run(&repl, "").await;
    assert!(told.failed && told.earlier[0].failed);
    assert!(told.earlier[0]
        .output
        .contains("The REPL was stopped together with its browser"));
    assert_eq!(run(&repl, "print(1)").await.output, "1\n");
}

#[tokio::test]
async fn dropping_the_repl_kills_the_worker_and_its_directory() {
    let repl = repl(Mode::Mcp);
    let (path, code) = heartbeat("drop");
    repl.exec(&code, Duration::from_millis(800)).await;
    started(&path).await;
    let state = repl.session().as_ref().unwrap().state.path().to_owned();
    assert!(state.exists());
    drop(repl);
    assert_stopped(&path).await;
    assert!(!state.exists(), "an unused directory was left behind");
}

#[tokio::test]
async fn cells_see_no_secrets_and_no_planted_files() {
    // Planted for the child only: these names are never real settings of the test process.
    std::env::set_var("BU_REPL_TEST_API_KEY", "leaked");
    std::env::set_var("BU_REPL_TEST_PLAIN", "leaked");
    let repl = repl(Mode::Mcp);
    let code = "import os, sys\nprint([k for k, v in os.environ.items() if v == 'leaked'], sys.path[-1] == os.getcwd(), sys.path[0] != os.getcwd())\ntry:\n    input()\nexcept EOFError:\n    print('no stdin')";
    assert_eq!(run(&repl, code).await.output, "[] True True\nno stdin\n");
    let absent = run(
        &repl,
        "print([n for n in ('start_remote_daemon', 'report_issue', 'solve_captcha', 'search', 'type_secret', 'screenshot', 'show_image', 'checkpoint', 'downloads') if n in globals()])",
    );
    assert_eq!(absent.await.output, "[]\n");
}

#[tokio::test]
async fn the_promised_names_need_no_import() {
    for mode in [Mode::Mcp, Mode::Agent] {
        let repl = repl(mode);
        let mut names = "Path activate_tab base64 capture_screenshot cdp click_at_xy close_tab current_tab dispatch_key \
             drain_events ensure_real_tab fill_input goto_url http_get iframe_target importlib js json list_tabs math \
             mimetypes new_tab os page_info press_key scroll switch_tab sys time type_text upload_file urllib urlparse \
             wait wait_for_element wait_for_load wait_for_network_idle"
            .split_whitespace()
            .collect::<Vec<_>>();
        if mode == Mode::Agent {
            names.extend(["checkpoint", "downloads", "screenshot", "show_image"]);
            names.sort();
        }
        let listed = run(
            &repl,
            "print(' '.join(sorted(n for n in globals() if not n.startswith('_'))))",
        );
        assert_eq!(listed.await.output.trim(), names.join(" "));
        let help = run(&repl, "help(iframe_target)").await.output;
        assert!(help.contains("The first cross-origin iframe"), "{help}");
    }
}

#[tokio::test]
async fn agent_cells_show_the_last_value_and_await() {
    let repl = repl(Mode::Agent);
    assert_eq!(run(&repl, "x = 20").await.output, "");
    assert_eq!(run(&repl, "x + 1").await.output, "21\n");
    assert_eq!(run(&repl, "print('p')\n'text'").await.output, "p\ntext\n");
    assert_eq!(
        run(&repl, "import asyncio\nawait asyncio.sleep(0, 'done')")
            .await
            .output,
        "done\n"
    );
    // Subprocess output belongs to the cell here: one runs at a time.
    assert_eq!(
        run(&repl, "import os\n_ = os.system('echo child')")
            .await
            .output,
        "child\n"
    );
    let exit = run(&repl, "raise SystemExit").await;
    assert!(exit.failed);
    assert_eq!(
        exit.output,
        "Error: SystemExit ignored; the REPL keeps running."
    );

    let failed = run(&repl, "print('kept')\nimport json\njson.loads('{')").await;
    assert!(failed.failed);
    assert!(
        failed.output.starts_with("kept\n\nError: Traceback"),
        "{}",
        failed.output
    );
    assert!(failed.output.contains("<cell "), "{}", failed.output);
    assert!(!failed.output.contains("decoder.py"), "{}", failed.output);
}

#[tokio::test]
async fn eval_hands_over_a_value_as_json() {
    let repl = repl(Mode::Agent);
    run(
        &repl,
        "import dataclasses, datetime\n@dataclasses.dataclass\nclass S:\n    title: str\n    on: object\ns = S('x', datetime.date(2026, 1, 2))",
    )
    .await;
    assert_eq!(
        repl.eval("[s, {'n': {1}}]").await.unwrap(),
        json!([{"title": "x", "on": "2026-01-02"}, {"n": [1]}])
    );
    assert_eq!(repl.eval("s.title").await.unwrap(), json!("x"));
    let error = repl.eval("missing").await.unwrap_err().to_string();
    assert!(
        error.contains("NameError: name 'missing' is not defined"),
        "{error}"
    );
    let error = repl.eval("float('nan')").await.unwrap_err().to_string();
    assert!(error.contains("not JSON compliant"), "{error}");
}

/// The host used to lose the whole message with the value, and every later output with it.
#[tokio::test]
async fn a_value_the_host_cannot_read_is_an_error_and_costs_nothing_else() {
    let repl = repl(Mode::Agent);
    run(&repl, "deep = []\nfor _ in range(200): deep = [deep]").await;
    for (expression, why) in [
        ("deep", "recursion limit exceeded"),
        ("{'id': 1, 'x': deep}", "recursion limit exceeded"),
    ] {
        let error = repl.eval(expression).await.unwrap_err().to_string();
        let start = format!("this value cannot be delivered as it is: {why}");
        assert!(error.starts_with(&start), "{expression}: {error}");
        assert_eq!(run(&repl, "print('alive')").await.output, "alive\n");
    }
    let text = repl.eval("json.dumps(deep)").await.unwrap();
    assert_eq!(text, json!("[".repeat(201) + &"]".repeat(201)));

    // The run has ended when somebody reads this one.
    run(&repl, "_ = checkpoint('deep.json', deep, partial=True)").await;
    assert_eq!(repl.partial().unwrap()["value"], text);
}

/// The host keeps 64 bits of a whole number: a long id came out as another one.
#[tokio::test]
async fn a_whole_number_that_would_be_rounded_is_not_delivered() {
    let repl = repl(Mode::Agent);
    run(&repl, "rows = [{'id': 0, 'wei': 12345678901234567890123}]").await;
    for (expression, number) in [
        ("rows", "12345678901234567890123"),
        ("2 ** 64", "18446744073709551616"),
        ("-2 ** 63 - 1", "-9223372036854775809"),
        ("[10 ** 400]", "1000000000"),
    ] {
        let error = repl.eval(expression).await.unwrap_err().to_string();
        let start = format!("Error: this value cannot be delivered as it is: {number}");
        assert!(error.starts_with(&start), "{expression}: {error}");
        assert_eq!(error.lines().count(), 1, "{expression}: {error}");
    }
    assert_eq!(
        repl.eval("[2 ** 64 - 1, -2 ** 63, 1e300, str(2 ** 64)]")
            .await
            .unwrap(),
        json!([u64::MAX, i64::MIN, 1e300, "18446744073709551616"])
    );
    let text = json!(r#"[{"id": 0, "wei": 12345678901234567890123}]"#);
    assert_eq!(repl.eval("json.dumps(rows)").await.unwrap(), text);
    run(&repl, "_ = checkpoint('rows.json', rows, partial=True)").await;
    assert_eq!(repl.partial().unwrap()["value"], text);
}

#[tokio::test]
async fn an_agent_cell_past_its_timeout_dies_with_its_children() {
    let repl = repl(Mode::Agent);
    let (path, code) = heartbeat("timeout");
    let saved = std::env::temp_dir().join(format!("bu-repl-saved-{}.json", std::process::id()));
    // With what the next cell imports: its time is short, and a loaded machine is slow to read files.
    run(
        &repl,
        &format!("import subprocess, sys, time\ncheckpoint({saved:?}, {{'a': [1]}}, partial=True)"),
    )
    .await;
    let code = format!("print('partial', flush=True)\n{code}");
    let began = Instant::now();
    let dead = repl.exec(&code, Duration::from_millis(900)).await;
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(dead.failed && !dead.still_running);
    assert!(
        dead.output
            .starts_with("partial\n\nError: Cell timed out after 0.9s. The REPL restarted: "),
        "{}",
        dead.output
    );
    assert_stopped(&path).await;
    let kept: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&saved).unwrap()).unwrap();
    assert_eq!(kept, json!({"a": [1]}));
    assert_eq!(repl.partial().unwrap()["value"], json!({"a": [1]}));
    std::fs::remove_file(saved).unwrap();

    let after = run(&repl, "'code' in globals()").await;
    assert_eq!(after.output, "False\n");

    // Dropping the call has to stop the cell too.
    let (path, code) = heartbeat("cancel");
    tokio::select! {
        ended = run(&repl, &code) => panic!("{ended:?}"),
        () = started(&path) => {}
    }
    assert_stopped(&path).await;
}

#[tokio::test]
async fn an_agent_cells_long_output_keeps_its_error() {
    let repl = repl(Mode::Agent);
    let long = run(&repl, "print('A' * 50_000)\n1/0").await;
    assert!(long.output.len() < 13_000, "{}", long.output.len());
    assert!(long.output.contains("[Truncated. Full captured output: "));
    assert!(long.output.ends_with("ZeroDivisionError: division by zero"));
}

#[tokio::test]
async fn agent_cells_run_in_their_workspace() {
    let repl = repl(Mode::Agent);
    let workspace = repl.workspace().unwrap();
    assert_eq!(
        run(&repl, "import os\nos.getcwd()").await.output.trim(),
        workspace.to_str().unwrap()
    );
    run(&repl, "_ = checkpoint('rows.json', [1])").await;
    run(&repl, "import os; os.kill(os.getpid(), 9)").await;
    let read = run(&repl, "print(open('rows.json').read())").await;
    assert!(!read.failed, "the restarted worker is elsewhere: {read:?}");
    assert_eq!(repl.workspace().unwrap(), workspace);
    repl.close().await;
    assert!(workspace.join("rows.json").is_file());
    std::fs::remove_dir_all(workspace).unwrap();
}
