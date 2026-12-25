//! Element states, typing, selecting and uploading through the MCP tools.

use super::{call, data_url, text_content, BrowserUseMcpServer};
use rmcp::model::CallToolResult;
use serde_json::{json, Value};

async fn open(html: &str) -> anyhow::Result<BrowserUseMcpServer> {
    let server = BrowserUseMcpServer::new();
    tool(&server, "browser_navigate", json!({"url": data_url(html)})).await?;
    Ok(server)
}

async fn tool(
    server: &BrowserUseMcpServer,
    name: &'static str,
    arguments: Value,
) -> anyhow::Result<CallToolResult> {
    Ok(server.call_browser_tool(call(name, arguments)).await?)
}

async fn elements(server: &BrowserUseMcpServer) -> anyhow::Result<Vec<Value>> {
    let state = tool(server, "browser_get_state", json!({})).await?;
    let state = state.structured_content.expect("structured state");
    Ok(state["interactive_elements"]
        .as_array()
        .expect("elements")
        .clone())
}

/// The nth indexed element with `tag`.
fn nth(elements: &[Value], tag: &str, n: usize) -> Value {
    elements
        .iter()
        .filter(|element| element["tag"] == tag)
        .nth(n)
        .unwrap_or_else(|| panic!("no {tag} number {n} in {elements:?}"))["index"]
        .clone()
}

async fn eval(server: &BrowserUseMcpServer, script: &str) -> anyhow::Result<Value> {
    server.actor().evaluate(script).await
}

const COUNTRIES: &str = "<title>Countries</title><select id=s \
    onchange='window.changes=(window.changes||0)+1'><option value=''>Pick</option>\
    <option value=ca>Canada</option><option value=cl>Chile</option>\
    <option value=kp>North Korea</option><option value=kr>South  Korea</option>\
    <option value=cu disabled>Cuba</option></select>";

#[tokio::test]
async fn typing_into_a_select_picks_the_option() -> anyhow::Result<()> {
    let server = open(COUNTRIES).await?;
    let select = nth(&elements(&server).await?, "select", 0);

    let typed = tool(
        &server,
        "browser_type",
        json!({"index": select, "text": "can"}),
    )
    .await?;
    assert_ne!(typed.is_error, Some(true), "{typed:?}");
    assert!(text_content(&typed).contains("Canada"), "{typed:?}");
    assert_eq!(eval(&server, "s.value").await?, "ca");

    // An ambiguous or unknown option changes nothing and names the choices.
    for (text, want) in [
        (
            "C",
            r#"several options start with "C". Options: Canada | Chile"#,
        ),
        (
            "Mars",
            r#"no option "Mars". Options: Pick | Canada | Chile"#,
        ),
        ("Cuba", r#"no option "Cuba""#),
    ] {
        let refused = tool(
            &server,
            "browser_type",
            json!({"index": select, "text": text}),
        )
        .await?;
        assert_eq!(refused.is_error, Some(true), "{text}: {refused:?}");
        assert!(
            text_content(&refused).contains(want),
            "{text}: {}",
            text_content(&refused)
        );
        assert_eq!(eval(&server, "[s.value, changes]").await?, json!(["ca", 1]));
    }
    Ok(())
}

#[tokio::test]
async fn an_ambiguous_option_label_is_refused() -> anyhow::Result<()> {
    let server = open(COUNTRIES).await?;
    let select = nth(&elements(&server).await?, "select", 0);
    let pick = |label: &'static str| json!({"index": select, "label": label});

    let refused = tool(&server, "browser_select_option", pick("Korea")).await?;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    let text = text_content(&refused);
    assert!(
        text.contains("North Korea") && text.contains("South Korea"),
        "{text}"
    );
    assert_eq!(eval(&server, "s.value").await?, "");

    let picked = tool(&server, "browser_select_option", pick("South")).await?;
    assert_ne!(picked.is_error, Some(true), "{picked:?}");
    assert_eq!(eval(&server, "s.value").await?, "kr");
    Ok(())
}

#[tokio::test]
async fn typing_reports_a_field_that_holds_something_else() -> anyhow::Result<()> {
    let server = open(
        "<title>Readback</title><input id=short maxlength=3><input id=plain>\
         <div id=rich contenteditable>old</div><input id=pw type=password maxlength=5>",
    )
    .await?;
    let found = elements(&server).await?;
    let type_into = |index: Value, text: &'static str| json!({"index": index, "text": text});

    let short = tool(
        &server,
        "browser_type",
        type_into(nth(&found, "input", 0), "Zurich"),
    )
    .await?;
    assert_eq!(
        text_content(&short),
        r#"Typed 'Zurich' into element 0 (field now shows "Zur")"#
    );
    let plain = tool(
        &server,
        "browser_type",
        type_into(nth(&found, "input", 1), "Zurich"),
    )
    .await?;
    assert_eq!(text_content(&plain), "Typed 'Zurich' into element 1");
    let rich = tool(
        &server,
        "browser_type",
        type_into(nth(&found, "div", 0), "two words"),
    )
    .await?;
    assert_eq!(text_content(&rich), "Typed 'two words' into element 2");

    // A password is never echoed, neither as typed nor as read back.
    let secret = tool(
        &server,
        "browser_type",
        type_into(nth(&found, "input", 2), "hunter2"),
    )
    .await?;
    assert_eq!(
        text_content(&secret),
        "Typed <7 characters, hidden> into element 3 (field now shows <5 characters, hidden>)"
    );
    Ok(())
}

#[tokio::test]
async fn a_password_typed_at_coordinates_is_not_echoed() -> anyhow::Result<()> {
    let server = open(
        "<title>Login</title><input id=pw type=password \
         style='position:absolute;left:10px;top:10px;width:200px;height:30px'>",
    )
    .await?;
    let typed = tool(
        &server,
        "browser_type",
        json!({"coordinate_x": 50, "coordinate_y": 25, "text": "hunter2"}),
    )
    .await?;
    assert_eq!(eval(&server, "pw.value").await?, "hunter2");
    assert_eq!(
        text_content(&typed),
        "Typed <7 characters, hidden> at coordinates (50, 25)"
    );
    Ok(())
}

#[tokio::test]
async fn fields_inside_iframes_and_shadow_roots_are_typed_and_selected() -> anyhow::Result<()> {
    let server = open(
        r#"<title>Nested</title>
        <iframe id=f width=400 height=120 srcdoc="<input id=i value=old oninput='window.inputs=(window.inputs||0)+1'><select id=s><option value=a>Alpha</option><option value=b>Beta</option></select>"></iframe>
        <div id=host>light child</div>
        <script>host.attachShadow({mode:'open'}).innerHTML = '<slot></slot><input id=i value=old>';</script>"#,
    )
    .await?;
    let found = elements(&server).await?;
    let frame_value = "f.contentDocument.getElementById('i').value";
    let shadow_value = "host.shadowRoot.getElementById('i').value";

    let framed = tool(
        &server,
        "browser_type",
        json!({"index": nth(&found, "input", 0), "text": "new"}),
    )
    .await?;
    assert_ne!(framed.is_error, Some(true), "{framed:?}");
    assert_eq!(eval(&server, frame_value).await?, "new", "iframe field");

    let shadowed = tool(
        &server,
        "browser_type",
        json!({"index": nth(&found, "input", 1), "text": "new"}),
    )
    .await?;
    assert_ne!(shadowed.is_error, Some(true), "{shadowed:?}");
    assert_eq!(eval(&server, shadow_value).await?, "new", "shadow field");
    assert_eq!(
        eval(&server, "host.textContent").await?,
        "light child",
        "clearing a shadow field must not touch the host"
    );

    let picked = tool(
        &server,
        "browser_select_option",
        json!({"index": nth(&found, "select", 0), "label": "Beta"}),
    )
    .await?;
    assert_ne!(picked.is_error, Some(true), "{picked:?}");
    assert_eq!(
        eval(&server, "f.contentDocument.getElementById('s').value").await?,
        "b"
    );
    Ok(())
}

#[tokio::test]
async fn a_select_shows_its_own_option_not_a_hidden_ones() -> anyhow::Result<()> {
    let server = open(
        r#"<title>Pairing</title><select style="display:none"><option>Hidden one</option></select>
        <iframe width=300 height=80 srcdoc="<select><option>First</option><option selected>Second</option></select>"></iframe>"#,
    )
    .await?;
    let found = elements(&server).await?;
    let select = found
        .iter()
        .find(|element| element["tag"] == "select")
        .expect("the visible select");
    assert_eq!(select["text"], "Second");
    Ok(())
}

#[tokio::test]
async fn elements_report_their_states() -> anyhow::Result<()> {
    let server = open(
        "<title>States</title><button aria-expanded=false>Details</button>\
         <button disabled>Unavailable</button><input aria-label=Works aria-disabled=true>\
         <input type=checkbox aria-label=Agree checked><input id=here aria-label=Here>\
         <div role=tab aria-selected=true tabindex=0>Tab one</div><button>Plain</button>",
    )
    .await?;
    // Not `autofocus`: Chromium applies that when it first paints, which can be after the load.
    eval(&server, "here.focus()").await?;
    let found = elements(&server).await?;
    let states = |text: &str| {
        found
            .iter()
            .find(|element| element["text"] == text)
            .unwrap_or_else(|| panic!("no {text:?} in {found:?}"))["states"]
            .clone()
    };
    assert_eq!(states("Details"), json!(["collapsed"]));
    assert_eq!(states("Unavailable"), json!(["disabled"]));
    assert_eq!(states("Works"), Value::Null, "it still accepts input");
    assert_eq!(states("Agree"), json!(["checked"]));
    assert_eq!(states("Here"), json!(["focused"]));
    assert_eq!(states("Tab one"), json!(["selected"]));
    assert_eq!(states("Plain"), Value::Null);
    Ok(())
}

const UPLOAD_PAGE: &str = r#"<title>Upload</title>
    <label for=cv>Upload your CV</label><input type=file id=cv name=resume style="display:none"
      onchange="document.title=[...this.files].map(f=>f.name+':'+f.size)">
    <iframe id=f width=300 height=80 srcdoc="<input type=file id=framed multiple>"></iframe>
    <div id=host></div><script>host.attachShadow({mode:'open'}).innerHTML='<input type=file id=shadowed>';</script>"#;

#[tokio::test]
async fn files_upload_by_index_and_by_selector() -> anyhow::Result<()> {
    let dir = std::env::temp_dir().join(format!("bu-upload-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let (cv, other) = (dir.join("cv.txt"), dir.join("other.txt"));
    std::fs::write(&cv, "hello local")?;
    std::fs::write(&other, "two")?;
    let server = open(UPLOAD_PAGE).await?;

    // The styled label is what a user sees; the input itself is listed last.
    let found = elements(&server).await?;
    let hidden = found.last().expect("elements");
    assert_eq!(
        (&hidden["tag"], &hidden["text"], &hidden["hidden"]),
        (&json!("input"), &json!("resume"), &json!(true)),
        "{found:?}"
    );
    assert!(found[..found.len() - 1]
        .iter()
        .all(|element| element["hidden"] == Value::Null));

    let done = tool(
        &server,
        "browser_upload_file",
        json!({"index": hidden["index"], "paths": [cv]}),
    )
    .await?;
    assert_ne!(done.is_error, Some(true), "{done:?}");
    assert!(
        text_content(&done).contains(cv.to_str().unwrap()),
        "{done:?}"
    );
    assert_eq!(eval(&server, "document.title").await?, "cv.txt:11");

    for (selector, paths, held) in [
        (
            "#framed",
            json!([cv, other]),
            "f.contentDocument.getElementById('framed').files.length",
        ),
        (
            "#shadowed",
            json!([cv]),
            "host.shadowRoot.getElementById('shadowed').files.length",
        ),
    ] {
        let done = tool(
            &server,
            "browser_upload_file",
            json!({"selector": selector, "paths": paths}),
        )
        .await?;
        assert_ne!(done.is_error, Some(true), "{selector}: {done:?}");
        assert_eq!(
            eval(&server, held).await?,
            json!(paths.as_array().unwrap().len()),
            "{selector}"
        );
    }

    // Chrome would accept each of these and hold an empty file.
    for path in [
        dir.join("missing.txt"),
        dir.clone(),
        "~/bu-missing.txt".into(),
    ] {
        let refused = tool(
            &server,
            "browser_upload_file",
            json!({"selector": "#cv", "paths": [path]}),
        )
        .await?;
        assert_eq!(refused.is_error, Some(true), "{path:?}");
        assert!(
            text_content(&refused).contains("is not a file"),
            "{refused:?}"
        );
    }
    let nowhere = tool(
        &server,
        "browser_upload_file",
        json!({"selector": "#nope", "paths": [cv]}),
    )
    .await?;
    assert!(
        text_content(&nowhere).contains("no element for #nope"),
        "{nowhere:?}"
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn an_upload_the_page_empties_again_is_not_an_error() -> anyhow::Result<()> {
    let server = open(
        "<title>Reset</title><input type=file \
         onchange=\"document.title='took '+this.files[0].name; this.value=''\">",
    )
    .await?;
    let file = std::env::temp_dir().join(format!("bu-reset-{}.txt", std::process::id()));
    std::fs::write(&file, "x")?;
    let done = tool(
        &server,
        "browser_upload_file",
        json!({"selector": "input", "paths": [file]}),
    )
    .await?;
    std::fs::remove_file(&file)?;
    assert_ne!(done.is_error, Some(true), "{done:?}");
    assert!(
        text_content(&done).contains("emptied the input"),
        "{done:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_hidden_file_input_is_not_clicked() -> anyhow::Result<()> {
    let server = open(UPLOAD_PAGE).await?;
    let index = elements(&server).await?.last().expect("elements")["index"].clone();
    let clicked = tool(&server, "browser_click", json!({ "index": index })).await?;
    assert_eq!(clicked.is_error, Some(true), "{clicked:?}");
    assert!(
        text_content(&clicked).contains("browser_upload_file"),
        "{clicked:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_upload_to_a_page_that_keeps_earlier_picks_works_twice() -> anyhow::Result<()> {
    let server = open(
        "<title>Merge</title><input id=many type=file multiple onchange=\"const all = new DataTransfer(); \
         for (const file of [...(window.kept || []), ...this.files]) all.items.add(file); \
         this.files = all.files; kept = [...all.files]\"><input id=one type=file>",
    )
    .await?;
    let dir = std::env::temp_dir().join(format!("bu-merge-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
    std::fs::write(&a, "a")?;
    std::fs::write(&b, "bbbb")?;
    let upload = |selector: &'static str, paths: Value| {
        tool(
            &server,
            "browser_upload_file",
            // Some clients send every optional argument.
            json!({"index": null, "selector": selector, "paths": paths}),
        )
    };
    let first = upload("#many", json!([a])).await?;
    let second = upload("#many", json!([b])).await?;
    let held = eval(&server, "[...many.files].map(file => file.name).join()").await?;
    let refused = upload("#one", json!([a, b])).await?;
    std::fs::remove_dir_all(&dir)?;
    assert_ne!(first.is_error, Some(true), "{first:?}");
    assert_ne!(second.is_error, Some(true), "{second:?}");
    assert_eq!(held, "a.txt,b.txt");
    assert!(
        text_content(&second).contains("also kept 1 file(s)"),
        "{second:?}"
    );
    assert_eq!(refused.is_error, Some(true));
    assert!(
        text_content(&refused).contains("took only 1 of 2 files"),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn typing_into_a_wrapper_fills_the_field_it_moves_focus_to() -> anyhow::Result<()> {
    let server = open(
        "<title>Combobox</title><div id=box role=combobox tabindex=-1 \
         onfocus=\"this.querySelector('input').focus()\"><span>Tags</span><input id=q value=old></div>\
         <div id=pick role=combobox tabindex=0>Pick <b>one</b></div>",
    )
    .await?;
    let found = elements(&server).await?;
    let typed = tool(
        &server,
        "browser_type",
        json!({"index": nth(&found, "div", 0), "text": "new"}),
    )
    .await?;
    assert_eq!(text_content(&typed), "Typed 'new' into element 0");
    assert_eq!(
        eval(&server, "[box.innerText.trim(), q.value]").await?,
        json!(["Tags", "new"])
    );
    // No field takes focus here, and what it shows is not a text to clear.
    let refused = tool(
        &server,
        "browser_type",
        json!({"index": nth(&found, "div", 1), "text": "x"}),
    )
    .await?;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    assert!(
        text_content(&refused).contains("a <div> takes no text"),
        "{refused:?}"
    );
    assert_eq!(
        eval(&server, "[pick.innerHTML, q.value]").await?,
        json!(["Pick <b>one</b>", "new"])
    );
    Ok(())
}

#[tokio::test]
async fn a_slider_or_colour_is_set_and_no_other_field_gets_the_text() -> anyhow::Result<()> {
    let server = open(
        "<title>Trip</title><input id=g><input id=b type=range value=50 step=5 \
         style='position:absolute;left:0;top:100px;width:200px;height:30px'>\
         <input id=c type=color><input id=agree type=checkbox>",
    )
    .await?;
    let found = elements(&server).await?;
    let type_into = |n: usize, text: &'static str| {
        let index = nth(&found, "input", n);
        tool(
            &server,
            "browser_type",
            json!({"index": index, "text": text}),
        )
    };
    type_into(0, "3").await?;
    let slid = type_into(1, "81").await?;
    assert_eq!(
        text_content(&slid),
        r#"Typed '81' into element 1 (field now shows "80")"#
    );
    let coloured = type_into(2, "#ff0000").await?;
    assert_eq!(text_content(&coloured), "Typed '#ff0000' into element 2");
    for (n, text) in [(1, "wide"), (1, ""), (2, "nothing"), (3, "yes")] {
        let refused = type_into(n, text).await?;
        assert_eq!(refused.is_error, Some(true), "{text:?}: {refused:?}");
    }
    let refused = tool(
        &server,
        "browser_type",
        json!({"coordinate_x": 100, "coordinate_y": 115, "text": "9"}),
    )
    .await?;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    assert!(
        text_content(&refused).contains("a range input has focus"),
        "{refused:?}"
    );
    assert_eq!(
        eval(&server, "[g.value, c.value, agree.checked]").await?,
        json!(["3", "#ff0000", false])
    );
    Ok(())
}

#[tokio::test]
async fn a_field_that_takes_no_text_keeps_its_value_and_says_why() -> anyhow::Result<()> {
    let server = open(
        "<title>Order</title><input id=o readonly value=A-1234><input id=d disabled value=B>\
         <label>Notes <textarea id=t readonly>kept</textarea></label><input id=f type=file>",
    )
    .await?;
    let found = elements(&server).await?;
    for (tag, n, why) in [
        ("input", 0, "browser_type failed: the field is read-only"),
        ("input", 1, "browser_type failed: the field is disabled"),
        ("textarea", 0, "browser_type failed: the field is read-only"),
        (
            "label",
            0,
            "browser_type failed: a <label> cannot take focus, so it takes no text; use the index \
             of the field it names",
        ),
        (
            "input",
            2,
            "browser_type failed: a file input takes no text: give it files with browser_upload_file",
        ),
    ] {
        let refused = tool(
            &server,
            "browser_type",
            json!({"index": nth(&found, tag, n), "text": "x"}),
        )
        .await?;
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert_eq!(text_content(&refused), why);
    }
    assert_eq!(
        eval(&server, "[o.value, d.value, t.value]").await?,
        json!(["A-1234", "B", "kept"])
    );
    Ok(())
}

#[tokio::test]
async fn what_a_secret_field_holds_is_nowhere_in_the_state() -> anyhow::Result<()> {
    let server = open(
        r#"<title>Secrets</title><label>Pw <input type=password></label>
        <label>Code <input autocomplete=one-time-code></label>
        <label><input autocomplete=cc-number></label>
        <label for=set>Set by the server</label><input id=set type=password value=preset-secret>
        <label>Month <select autocomplete=cc-exp-month><option>--</option><option>April</option></select></label>
        <iframe width=400 height=80 srcdoc="<label>Framed <input type=password></label>"></iframe>
        <input type=submit name=change_password value="Change password">"#,
    )
    .await?;
    let found = elements(&server).await?;
    // In document order: the one inside the frame comes before the button.
    for (n, secret) in [
        (0, "hunter2"),
        (1, "998877"),
        (2, "4111111111111111"),
        (4, "swordfish"),
    ] {
        let typed = tool(
            &server,
            "browser_type",
            json!({"index": nth(&found, "input", n), "text": secret}),
        )
        .await?;
        assert!(
            text_content(&typed).contains("characters, hidden>"),
            "{typed:?}"
        );
    }
    eval(
        &server,
        "document.querySelector('select').selectedIndex = 1",
    )
    .await?;

    let found = elements(&server).await?;
    let shown = serde_json::to_string(&found)?;
    for secret in [
        "hunter2",
        "998877",
        "4111",
        "preset-secret",
        "swordfish",
        "April",
    ] {
        assert!(!shown.contains(secret), "{secret} leaked: {shown}");
    }
    // The fields can still be told apart.
    let texts: Vec<&str> = found
        .iter()
        .filter(|element| element["tag"] != "label")
        .map(|element| element["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        texts,
        [
            "Pw",
            "Code",
            "",
            "Set by the server",
            "Month",
            "Framed",
            "Change password"
        ]
    );
    assert_eq!(found[0]["text"], "Pw", "the label itself");
    Ok(())
}

#[tokio::test]
async fn elements_in_an_iframe_have_their_labels_and_states() -> anyhow::Result<()> {
    let server = open(
        r#"<title>Framed</title><iframe width=500 height=120 srcdoc="<button aria-expanded=true>Menu</button>
        <button disabled>Off</button><label>Nm <input></label>
        <iframe width=200 height=60 srcdoc='<button aria-expanded=false>Deep</button>'></iframe>"></iframe>"#,
    )
    .await?;
    let found = elements(&server).await?;
    let states = |text: &str| {
        found
            .iter()
            .find(|element| element["tag"] == "button" && element["text"] == text)
            .unwrap_or_else(|| panic!("no {text:?} in {found:?}"))["states"]
            .clone()
    };
    assert_eq!(states("Menu"), json!(["expanded"]));
    assert_eq!(states("Off"), json!(["disabled"]));
    assert_eq!(states("Deep"), json!(["collapsed"]));
    let input = found.iter().find(|element| element["tag"] == "input");
    assert_eq!(input.expect("the input")["text"], "Nm");
    Ok(())
}
