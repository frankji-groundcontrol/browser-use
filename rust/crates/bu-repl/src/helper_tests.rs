//! Helpers without a browser: `http_get`, and the exact commands the others send, recorded by a
//! stand-in for the worker's one CDP function.

use std::time::Duration;

use bu_actor::{ActorHandle, BrowserUrlPolicy};

use crate::{
    test_server::{answer, html, redirect, Server},
    CellOutcome, Mode, Repl,
};

async fn run(repl: &Repl, code: &str) -> CellOutcome {
    repl.exec(code, Duration::from_secs(30)).await
}

/// Runs `code` with every CDP call recorded in `calls` and answered by `answer(method, params)`.
async fn recorded(answer: &str, code: &str) -> String {
    let repl = Repl::new(ActorHandle::spawn(), Mode::Mcp);
    let setup = format!(
        "import __main__ as worker\ncalls = []\ndef stub(method, session_id=None, timeout=20.0, **params):\n    calls.append((method, session_id, timeout, params))\n    return answer(method, params)\nworker._cdp = stub\nworker._ask = lambda op, **f: {{'targetId': 'T'}} if op == 'current_tab' else None\n{answer}"
    );
    let ready = run(&repl, &setup).await;
    assert!(!ready.failed, "{}", ready.output);
    run(&repl, code).await.output
}

#[tokio::test]
async fn press_key_sends_what_a_us_keyboard_sends() {
    let keys = recorded(
        "def answer(m, p): return {}",
        "for key, modifiers in [('a',0),('A',0),('@',0),('.',0),('é',0),('Enter',0),('Tab',0),('a',4),('F5',0)]:\n    press_key(key, modifiers)\n    print([(p['type'], p['code'], p['windowsVirtualKeyCode'], p['modifiers'], p.get('text')) for _, _, _, p in calls]); calls.clear()\ncdp('Input.dispatchKeyEvent', type='keyDown', nativeVirtualKeyCode=65); print(calls[0][3])",
    )
    .await;
    assert_eq!(
        keys,
        "[('keyDown', 'KeyA', 65, 0, None), ('char', 'KeyA', 65, 0, 'a'), ('keyUp', 'KeyA', 65, 0, None)]\n\
         [('keyDown', 'KeyA', 65, 8, None), ('char', 'KeyA', 65, 8, 'A'), ('keyUp', 'KeyA', 65, 8, None)]\n\
         [('keyDown', 'Digit2', 50, 8, None), ('char', 'Digit2', 50, 8, '@'), ('keyUp', 'Digit2', 50, 8, None)]\n\
         [('keyDown', 'Period', 190, 0, None), ('char', 'Period', 190, 0, '.'), ('keyUp', 'Period', 190, 0, None)]\n\
         [('keyDown', '', 0, 0, None), ('char', '', 0, 0, 'é'), ('keyUp', '', 0, 0, None)]\n\
         [('keyDown', 'Enter', 13, 0, '\\r'), ('keyUp', 'Enter', 13, 0, None)]\n\
         [('keyDown', 'Tab', 9, 0, '\\t'), ('keyUp', 'Tab', 9, 0, None)]\n\
         [('keyDown', 'KeyA', 65, 4, 'a'), ('keyUp', 'KeyA', 65, 4, None)]\n\
         [('keyDown', 'F5', 0, 0, None), ('keyUp', 'F5', 0, 0, None)]\n\
         {'type': 'keyDown'}\n"
    );
}

#[tokio::test]
async fn cdp_parameters_are_keywords_of_any_name() {
    let repl = Repl::new(ActorHandle::spawn(), Mode::Mcp);
    let code = "import __main__ as worker\nsent = []\nworker._ask = lambda op, **fields: sent.append(fields)\n\
        cdp('Runtime.evaluate', expression='1', timeout=1000, _response_timeout=3)\nprint(sent[0]['params'], sent[0]['timeout'])\n\
        try: cdp('DOM.getDocument', {'depth': 1})\nexcept TypeError as e: print(e)\nprint(len(sent))";
    assert_eq!(
        run(&repl, code).await.output,
        "{'expression': '1', 'timeout': 1000} 3\n\
         cdp(): CDP parameters are keywords, as in cdp('DOM.getDocument', depth=-1); the second argument is a session id\n1\n"
    );
}

#[tokio::test]
async fn js_decodes_every_kind_of_answer() {
    let answers = r#"
def answer(m, p):
    e = p.get('expression')
    if e == 'nan': return {'result': {'unserializableValue': 'NaN'}}
    if e == 'big': return {'result': {'unserializableValue': '123n'}}
    if e == 'zero': return {'result': {'unserializableValue': '-0'}}
    if e == 'undefined': return {'result': {'type': 'undefined'}}
    if e == 'slow': raise worker.ResponseTimeout('late')
    if e == 'return 1': return {'result': {}, 'exceptionDetails': {'text': 'Uncaught', 'exception': {'description': 'SyntaxError: Illegal return statement'}}}
    if e == '(function(){return 1})()': return {'result': {'value': 1}}
    if e == 'frame': return {'result': {'value': 'inside'}}
    if m == 'Target.attachToTarget': return {'sessionId': 'S'}
    if m == 'Target.detachFromTarget': raise RuntimeError("{'message': 'No session with given id'}")
    return {'result': {'type': 'object', 'subtype': 'error'}, 'exceptionDetails': {'lineNumber': 0, 'columnNumber': 5, 'exception': {'value': 'thrown'}}}
"#;
    let output = recorded(
        answers,
        "print(js('nan'), js('big'), js('zero'), js('undefined'), js('return 1'), js('frame', target_id='F'))\nprint([c[1] for c in calls[-3:]])\nfor bad in ('throw\\n1', 'slow'):\n    try: js(bad)\n    except RuntimeError as e: print(e)",
    )
    .await;
    assert_eq!(
        output,
        "nan 123 -0.0 None 1 inside\n[None, 'S', None]\n\
         JavaScript evaluation failed at line 0, column 5: thrown; expression: throw\\n1\n\
         Runtime.evaluate timed out; expression: slow\n"
    );
}

#[tokio::test]
async fn page_info_reports_a_dialog_that_opens_while_it_asks_the_page() {
    let output = recorded(
        "def answer(m, p): raise worker.ResponseTimeout('no answer')",
        "seen = iter([None, {'type': 'alert', 'message': 'hi'}, None, None])\nworker._ask = lambda op, **f: next(seen)\nprint(page_info())\ntry: page_info()\nexcept RuntimeError as e: print(str(e)[:26])",
    )
    .await;
    assert_eq!(
        output,
        "{'dialog': {'type': 'alert', 'message': 'hi'}}\nRuntime.evaluate timed out\n"
    );
}

#[tokio::test]
async fn an_upload_through_the_page_removes_its_parts_once() {
    let output = recorded(
        r#"
fails, count = None, 1
def answer(m, p):
    code = p['functionDeclaration']
    if 'this.type' in code: return {'result': {'value': 'file'}}
    if code == fails: raise RuntimeError('lost connection')
    return {'result': {'value': count if code == worker._SET else None}}
"#,
        r#"
import tempfile
path = Path(tempfile.mkdtemp()) / 'a.txt'
path.write_bytes(b'hello')
names = {worker._PUT: 'put', worker._SET: 'set'}
for fails, count in ((None, 1), (None, 0), (None, None), (worker._PUT, 1), (worker._SET, 1)):
    calls.clear()
    try: result = worker._set_files(None, 'NODE', path, through_page=True)
    except RuntimeError as e: result = e
    print(result, [names.get(p['functionDeclaration'], 'delete') for _, _, _, p in calls[1:]])
"#,
    )
    .await;
    assert_eq!(
        output,
        "1 ['put', 'set']\n0 ['put', 'set']\nNone ['put', 'set', 'delete']\n\
         lost connection ['put', 'delete']\nlost connection ['put', 'set', 'delete']\n"
    );
}

#[tokio::test]
async fn a_hidden_tab_is_activated_only_when_its_capture_times_out() {
    let answers = r#"
state, stalls = 'visible', False
def answer(m, p):
    global stalls
    if m == 'Runtime.evaluate': return {'result': {'value': state}}
    if m == 'Page.captureScreenshot' and stalls:
        stalls = False
        raise worker.ResponseTimeout('no frame')
    return {'data': ''}
"#;
    let output = recorded(
        answers,
        "for state, stalls in (('visible', False), ('hidden', False), ('hidden', True)):\n    cdp('Page.captureScreenshot', format='png')\n    print([(m.split('.')[1], t) for m, _, t, _ in calls]); calls.clear()\ncdp('Page.captureScreenshot', 'SESSION')\nprint([(m, s) for m, s, _, _ in calls])",
    )
    .await;
    assert_eq!(
        output,
        "[('evaluate', 5.0), ('captureScreenshot', 60.0)]\n\
         [('evaluate', 5.0), ('captureScreenshot', 10.0)]\n\
         [('evaluate', 5.0), ('captureScreenshot', 10.0), ('activateTarget', 20.0), ('captureScreenshot', 60.0)]\n\
         [('Page.captureScreenshot', 'SESSION')]\n"
    );
}

#[tokio::test]
async fn http_get_returns_text_bytes_and_errors() {
    // gzip of 'héllo'
    let gzip = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff\xcb\x38\xbc\x32\x27\x27\x1f\x00\x36\x82\x3b\x9e\x06\x00\x00\x00";
    let server = Server::start(move |path| {
        Some(match path {
            "/text" => html("héllo"),
            "/zip" => answer("200 OK", "X: y", vec![0x50, 0x4b, 0xff, 0x00]),
            "/gzip" => answer("200 OK", "Content-Encoding: gzip", gzip.to_vec()),
            "/hop" => redirect("/text"),
            "/slow" => html("late").after(Duration::from_secs(5)),
            _ => return None,
        })
    })
    .await;
    let repl = Repl::new(ActorHandle::spawn(), Mode::Mcp);
    let code = format!(
        "base = {:?}\nprint(http_get(base + '/text', headers={{'Authorization': 'Bearer x'}}), http_get(base + '/zip'), http_get(base + '/gzip'), http_get(base + '/hop'))\ntry: http_get(base + '/gone')\nexcept urllib.error.HTTPError as e: print(e.code, e.read())\ntry: http_get(base + '/slow', timeout=0.3)\nexcept TimeoutError as e: print('timeout')\ntry: http_get('http://127.0.0.1:1/')\nexcept urllib.error.URLError as e: print('refused' in str(e))",
        server.url("")
    );
    let result = run(&repl, &code).await;
    assert_eq!(
        result.output,
        "héllo b'PK\\xff\\x00' héllo héllo\n404 b'nope'\ntimeout\nTrue\n"
    );
    let first = server.requests()[0].to_ascii_lowercase();
    assert!(first.contains("authorization: bearer x") && first.contains("user-agent: mozilla/5.0"));
    assert!(result.notices.is_empty(), "no browser was used");
}

#[tokio::test]
async fn http_get_refuses_a_body_that_would_fill_the_memory() {
    let server = Server::start(|_| Some(answer("200 OK", "X: y", vec![b'a'; 100_000_001]))).await;
    let repl = Repl::new(ActorHandle::spawn(), Mode::Mcp);
    let code = format!(
        "try: print(len(http_get({:?})))\nexcept urllib.error.URLError as e: print(e)",
        server.url("/")
    );
    let output = run(&repl, &code).await.output;
    assert!(
        output.contains("more than 100 MB") && output.contains("urllib"),
        "{output}"
    );
}

#[tokio::test]
async fn http_get_checks_every_redirect_hop() -> anyhow::Result<()> {
    let blocked = Server::start(|_| Some(html("secret"))).await;
    let target = blocked.url("/secret");
    let open = Server::start(move |_| Some(redirect(&target))).await;
    let actor = ActorHandle::spawn();
    actor
        .set_policy(BrowserUrlPolicy {
            allowed_domains: vec!["localhost".into()],
            ..Default::default()
        })
        .await?;
    let repl = Repl::new(actor, Mode::Mcp);
    let code = format!(
        "for url in ({:?}, {:?}, 'file:///etc/passwd'):\n    try: print(http_get(url))\n    except PermissionError as e: print(e)",
        format!("http://localhost:{}/", open.port),
        blocked.url("/"),
    );
    assert_eq!(
        run(&repl, &code).await.output,
        "blocked: 127.0.0.1 is not in allowed_domains (localhost)\n\
         blocked: 127.0.0.1 is not in allowed_domains (localhost)\n\
         blocked: \"file:///etc/passwd\" is a file: URL or has no host, and the browser is limited to allowed_domains (localhost)\n"
    );
    assert_eq!(open.requests().len(), 1);
    assert!(
        blocked.requests().is_empty(),
        "the blocked host was reached"
    );
    Ok(())
}
