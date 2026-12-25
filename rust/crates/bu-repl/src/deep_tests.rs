//! JSON nested deeper than it can be read, to and from a real headless Chromium.

use std::time::Duration;

use bu_actor::ActorHandle;

use crate::{Mode, Repl};

#[tokio::test]
async fn an_answer_nested_too_deep_fails_at_once_and_says_what_to_use() {
    let actor = ActorHandle::spawn();
    let repl = Repl::new(actor.clone(), Mode::Mcp);
    let code = r#"
import json, time
def attempt(ask):
    began = time.monotonic()
    try: print('answered', ask())
    except RuntimeError as e: print(e)
    if time.monotonic() - began > 5: print('waited')
goto_url('data:text/html,<p>'); cdp('DOM.enable')
# serde_json refuses the first answer; Chrome does not even send the second one.
for depth in (100, 500):
    js(f"document.body.innerHTML = '<div>'.repeat({depth}) + 'bottom'")
    attempt(lambda: cdp('DOM.getDocument', depth=-1))
    nodes = cdp('DOM.getFlattenedDocument', depth=-1, pierce=True)['nodes']
    print(sum(node['localName'] == 'div' for node in nodes))
nest = '(() => { let a = []; for (let i = 0; i < 200; i++) a = [a]; return %s })()'
attempt(lambda: js(nest % 'a'))
print(len(str(json.loads(js(nest % 'JSON.stringify(a)')))))
deep = json.loads('[' * 200 + ']' * 200)
attempt(lambda: cdp('Runtime.callFunctionOn', functionDeclaration='a => a', arguments=[{'value': deep}]))
"#;
    let outcome = repl.exec(code, Duration::from_secs(60)).await;
    actor.shutdown().await.unwrap();
    let lines: Vec<_> = outcome.output.lines().collect();
    let [dom, listed, refused, all, object, whole, parameters] = lines[..] else {
        panic!("{outcome:?}");
    };
    let wants =
        "DOM.getDocument: the answer is nested too deep to read. Read the page with js(...)";
    assert!(dom.starts_with(wants), "{dom}");
    assert!(dom.contains("cdp('DOM.getFlattenedDocument', depth=-1, pierce=True)"));
    assert_eq!((listed, refused, all), ("100", dom, "500"));
    let wants = "Runtime.evaluate: the answer is nested too deep to read. Ask for less";
    assert!(object.starts_with(wants), "{object}");
    assert_eq!(whole, "402");
    let wants = "these parameters cannot be sent: recursion limit exceeded";
    assert!(parameters.starts_with(wants), "{parameters}");
}
