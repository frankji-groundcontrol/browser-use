use super::low_level_tools;
#[cfg(feature = "live-chrome")]
use super::BrowserUseMcpServer;
#[cfg(feature = "live-chrome")]
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
#[cfg(feature = "live-chrome")]
use rmcp::model::CallToolRequestParams;
#[cfg(feature = "live-chrome")]
use rmcp::model::ErrorCode;
use serde_json::json;
#[cfg(feature = "live-chrome")]
use serde_json::{Map, Value};
#[cfg(feature = "live-chrome")]
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
#[cfg(feature = "live-chrome")]
use tokio::task::JoinSet;
#[cfg(feature = "live-chrome")]
use tokio::time::{timeout, Duration};

#[cfg(feature = "live-chrome")]
mod app_links;
#[cfg(feature = "live-chrome")]
mod capture;
#[cfg(feature = "live-chrome")]
mod cells;
#[cfg(feature = "live-chrome")]
mod clicks;
#[cfg(feature = "live-chrome")]
mod closed_tabs;
#[cfg(feature = "live-chrome")]
mod deep_pages;
#[path = "extract_tests.rs"]
mod extract_tests;
#[cfg(feature = "live-chrome")]
mod forms;
#[cfg(feature = "live-chrome")]
mod navigation;
#[cfg(feature = "live-chrome")]
mod page_events;

/// The one place that states how many tools the server lists.
const TOOL_COUNT: usize = 23;

#[test]
fn tools_list_returns_the_low_level_tools() {
    let tools = low_level_tools();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();

    // Python has 16 tools; 15 are byte-identical here and browser_type extends
    // its schema with coordinate mode (index is no longer required).
    // browser_set_viewport, browser_read_clipboard, browser_select_option,
    // browser_paste_at_coordinates, browser_press_key, and browser_upload_file
    // are this fork's deliberate additions. browser_exec is upstream 1.0's.
    assert_eq!(tools.len(), TOOL_COUNT);
    assert_eq!(
        names,
        [
            "browser_navigate",
            "browser_click",
            "browser_type",
            "browser_paste_at_coordinates",
            "browser_press_key",
            "browser_select_option",
            "browser_upload_file",
            "browser_get_state",
            "browser_extract_content",
            "browser_get_html",
            "browser_screenshot",
            "browser_set_viewport",
            "browser_read_clipboard",
            "browser_scroll",
            "browser_go_back",
            "browser_list_tabs",
            "browser_switch_tab",
            "browser_close_tab",
            "retry_with_browser_use_agent",
            "browser_list_sessions",
            "browser_close_session",
            "browser_close_all",
            "browser_exec",
        ]
    );
    let extract = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "browser_extract_content")
        .expect("extract tool should be listed");
    assert_eq!(
        serde_json::to_value(extract.input_schema.as_ref()).unwrap(),
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What information to extract from the page"},
                "extract_links": {
                    "type": "boolean",
                    "description": "Whether to include links in the extraction",
                    "default": false
                }
            },
            "required": ["query"]
        })
    );
    let retry = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "retry_with_browser_use_agent")
        .expect("retry_with_browser_use_agent tool should be listed");
    assert_eq!(
            retry.description.as_deref(),
            Some(
            "Retry a task using the browser-use agent. Only use this as a last resort if you fail to interact with a page multiple times. The agent writes Python that runs on this machine as the user, with their files and network access. A run stops acting after about 28 minutes and returns what it has."
            )
        );
    assert_eq!(
        serde_json::to_value(retry.input_schema.as_ref()).unwrap(),
        json!({
            "type": "object",
            "properties": {
                "task": {
                    "type": "string",
                    "description": "The high-level goal and detailed step-by-step description of the task the AI browser agent needs to attempt, along with any relevant data needed to complete the task and info about previous attempts."
                },
                "max_steps": {
                    "type": "integer",
                    "description": "Maximum number of steps an agent can take.",
                    "default": 100
                },
                "model": {
                    "type": "string",
                    "description": "LLM model to use (e.g., gpt-4o, claude-3-opus-20240229). Defaults to the configured model."
                },
                "allowed_domains": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "List of domains the agent is allowed to visit (security feature). Omit to use the server-configured profile defaults. An empty list is treated the same as omitting the argument and will NOT disable server-configured restrictions."
                },
                "use_vision": {
                    "type": "boolean",
                    "description": "Whether to use vision capabilities (screenshots) for the agent",
                    "default": true
                },
                "judge": {
                    "type": "boolean",
                    "description": "Have the same model judge the finished run against the task, in one more request. Its verdict is reported apart from the agent's own.",
                    "default": true
                },
                "judge_context": {
                    "type": "string",
                    "description": "Your own criteria or the expected answer, which the judge puts first"
                }
            },
            "required": ["task"]
        })
    );
}

#[test]
fn read_only_tools_carry_read_only_hint_annotations() {
    // Upstream marks the read-only tools with readOnlyHint so clients can skip
    // confirmation for them (browser-use commit c0d0542be). Parity: annotate the
    // same five. browser_read_clipboard is this fork's addition and is equally
    // a pure read, so it is annotated too; browser_extract_content is
    // deliberately NOT (upstream leaves the LLM-calling tool unannotated).
    let tools = low_level_tools();
    let read_only = [
        "browser_get_state",
        "browser_get_html",
        "browser_screenshot",
        "browser_list_tabs",
        "browser_list_sessions",
        "browser_read_clipboard",
    ];
    for name in read_only {
        let tool = tools
            .iter()
            .find(|tool| tool.name.as_ref() == name)
            .unwrap_or_else(|| panic!("{name} should be listed"));
        let annotations = tool
            .annotations
            .as_ref()
            .unwrap_or_else(|| panic!("{name} should carry annotations"));
        assert_eq!(
            annotations.read_only_hint,
            Some(true),
            "{name} should be annotated readOnlyHint=true"
        );
    }

    let mutating = [
        "browser_navigate",
        "browser_click",
        "browser_type",
        "browser_paste_at_coordinates",
        "browser_press_key",
        "browser_select_option",
        "browser_upload_file",
        "browser_scroll",
        "browser_go_back",
        "browser_switch_tab",
        "browser_close_tab",
        "retry_with_browser_use_agent",
        "browser_close_session",
        "browser_close_all",
        "browser_set_viewport",
        "browser_extract_content",
    ];
    for name in mutating {
        let tool = tools
            .iter()
            .find(|tool| tool.name.as_ref() == name)
            .unwrap_or_else(|| panic!("{name} should be listed"));
        assert!(
            tool.annotations.is_none(),
            "{name} must stay unannotated, matching upstream"
        );
    }

    // Arbitrary code as the user: clients must not take it for one more browser action.
    let exec = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "browser_exec")
        .and_then(|tool| tool.annotations.as_ref())
        .expect("browser_exec should carry annotations");
    assert_eq!(exec.read_only_hint, Some(false));
    assert_eq!(exec.destructive_hint, Some(true));
    assert_eq!(exec.open_world_hint, Some(true));

    // Every tool must appear in exactly one of the groups above, so a new tool
    // cannot be added without a deliberate decision about its annotation.
    for tool in &tools {
        let name = tool.name.as_ref();
        assert!(
            read_only.contains(&name) || mutating.contains(&name) || name == "browser_exec",
            "{name} is classified as neither read-only nor mutating"
        );
    }
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn navigate_then_get_state_uses_live_browser() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();

    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": "data:text/html,<title>MCP Live</title><h1>OK</h1>"}),
        ))
        .await?;

    let result = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?;
    let state = result
        .structured_content
        .expect("browser_get_state should return structured JSON");

    assert_eq!(state["title"], "MCP Live");
    assert!(state["url"].as_str().unwrap().starts_with("data:text/html"));
    assert_eq!(state["tabs"].as_array().unwrap().len(), 1);

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn set_viewport_changes_css_width_and_clears() -> anyhow::Result<()> {
    // The page reports window.innerWidth at load, so the viewport is set BEFORE
    // navigating: that reads the applied override deterministically instead of
    // racing the resize event.
    const REPORTER: &str = "browser_navigate";
    let width_page = json!({
        "url": "data:text/html,<title>VP</title><div id=w>?</div><script>document.getElementById('w').textContent=window.innerWidth</script>"
    });
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(REPORTER, width_page.clone()))
        .await?;

    let applied = server
        .call_browser_tool(call(
            "browser_set_viewport",
            json!({"width": 377, "height": 844}),
        ))
        .await?;
    assert_eq!(text_content(&applied), "Viewport set to 377x844");
    let one_side = server
        .call_browser_tool(call(
            "browser_set_viewport",
            json!({"width": 377, "height": 0}),
        ))
        .await?;
    let height = server.actor().evaluate("innerHeight").await?;
    assert_eq!(
        text_content(&one_side),
        format!("Viewport set to 377x{height}")
    );

    server
        .call_browser_tool(call(REPORTER, width_page.clone()))
        .await?;
    let html = server
        .call_browser_tool(call("browser_get_html", json!({"selector": "#w"})))
        .await?;
    assert!(
        text_content(&html).contains("377"),
        "viewport override should drive window.innerWidth, got {}",
        text_content(&html)
    );

    // mobile=true is real device emulation: a page WITHOUT <meta viewport> gets
    // Chrome's 980px fallback layout viewport (same as a real phone), and only a
    // width=device-width page lays out at the requested width. Pin both so the
    // 980 surprise is documented rather than rediscovered.
    let mobile_page = json!({
        "url": "data:text/html,<meta name=viewport content='width=device-width'><div id=w>?</div><script>document.getElementById('w').textContent=window.innerWidth</script>"
    });
    server
        .call_browser_tool(call(
            "browser_set_viewport",
            json!({"width": 377, "height": 844, "mobile": true}),
        ))
        .await?;
    server
        .call_browser_tool(call(REPORTER, width_page.clone()))
        .await?;
    assert!(
        text_content(
            &server
                .call_browser_tool(call("browser_get_html", json!({"selector": "#w"})))
                .await?
        )
        .contains("980"),
        "mobile emulation of a non-responsive page should fall back to 980px"
    );
    server
        .call_browser_tool(call(REPORTER, mobile_page))
        .await?;
    assert!(
        text_content(
            &server
                .call_browser_tool(call("browser_get_html", json!({"selector": "#w"})))
                .await?
        )
        .contains("377"),
        "mobile emulation of a width=device-width page should use the set width"
    );

    let cleared = server
        .call_browser_tool(call(
            "browser_set_viewport",
            json!({"width": 0, "height": 0}),
        ))
        .await?;
    // The window has a size of its own, so the reply names it.
    let inner = server
        .actor()
        .evaluate("innerWidth + 'x' + innerHeight")
        .await?;
    assert_eq!(
        text_content(&cleared),
        format!(
            "Viewport override cleared; the window is {}",
            inner.as_str().unwrap()
        )
    );

    server.call_browser_tool(call(REPORTER, width_page)).await?;
    let restored = server
        .call_browser_tool(call("browser_get_html", json!({"selector": "#w"})))
        .await?;
    assert!(
        !text_content(&restored).contains("377"),
        "clearing the override should restore the window width, got {}",
        text_content(&restored)
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn low_level_tools_use_live_browser_without_dom_serializer() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();

    server
            .call_browser_tool(call(
                "browser_navigate",
                json!({"url": "data:text/html,<title>Low Tools</title><main id='app'>OK</main><div style='height:2000px'></div>"}),
            ))
            .await?;

    let html = server
        .call_browser_tool(call("browser_get_html", json!({"selector": "#app"})))
        .await?;
    assert_eq!(text_content(&html), "<main id=\"app\">OK</main>");

    let screenshot = server
        .call_browser_tool(call("browser_screenshot", json!({"full_page": false})))
        .await?;
    assert_eq!(screenshot.content.len(), 2);
    assert!(text_content(&screenshot).contains("\"size_bytes\""));
    assert!(matches!(
        screenshot.content.get(1),
        Some(rmcp::model::ContentBlock::Image(image))
            if image.mime_type == "image/jpeg" && !image.data.is_empty()
    ));

    assert_eq!(
        text_content(
            &server
                .call_browser_tool(call("browser_scroll", json!({"direction": "down"})))
                .await?
        ),
        "Scrolled down"
    );

    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": "data:text/html,<title>Second</title>"}),
        ))
        .await?;
    assert_eq!(
        text_content(
            &server
                .call_browser_tool(call("browser_go_back", json!({})))
                .await?
        ),
        "Navigated back"
    );

    let tabs = server
        .call_browser_tool(call("browser_list_tabs", json!({})))
        .await?;
    assert!(text_content(&tabs).contains("Low Tools"));

    let sessions = server
        .call_browser_tool(call("browser_list_sessions", json!({})))
        .await?;
    assert!(text_content(&sessions).contains("default"));

    let closed = server
        .call_browser_tool(call(
            "browser_close_session",
            json!({"session_id": "default"}),
        ))
        .await?;
    assert_eq!(text_content(&closed), "Successfully closed session default");

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn selector_map_powers_state_click_and_type() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();

    server
            .call_browser_tool(call(
                "browser_navigate",
                json!({
                    "url": "data:text/html,<title>Selectors</title><button id=b onclick='this.dataset.clicked=\"yes\"'>Go</button><input id=i>"
                }),
            ))
            .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("state should include interactive elements");
    let button_index = indexed_element(elements, "button", "Go");
    let input_index = indexed_element(elements, "input", "");

    server
        .call_browser_tool(call("browser_click", json!({"index": button_index})))
        .await?;
    server
        .call_browser_tool(call(
            "browser_type",
            json!({"index": input_index, "text": "typed"}),
        ))
        .await?;

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn select_option_sets_native_select_by_value() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let html = r#"
        <title>Select By Value</title>
        <select id="s">
            <option value="">Pick a country</option>
            <option value="us">United States</option>
            <option value="ca">Canada</option>
        </select>
    "#;
    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");
    let select_index = elements
        .iter()
        .find(|e| e["tag"] == "select")
        .and_then(|e| e["index"].as_i64())
        .expect("a <select> element should be indexed");

    server
        .call_browser_tool(call(
            "browser_select_option",
            json!({"index": select_index, "value": "us"}),
        ))
        .await?;

    let value = server
        .actor()
        .evaluate("document.getElementById('s').value")
        .await?;
    assert_eq!(
        value,
        json!("us"),
        "select value should be 'us' after select_option"
    );

    // The selector map should now report the selected option's label as the
    // element text (not the concatenated option labels).
    let state_after = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements_after = state_after["interactive_elements"]
        .as_array()
        .expect("elements should be an array");
    let select_text = elements_after
        .iter()
        .find(|e| e["tag"] == "select")
        .and_then(|e| e["text"].as_str())
        .expect("select should still be in the map");
    assert_eq!(
        select_text, "United States",
        "get_state should report the selected option's label, not concatenated options: {select_text:?}"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn select_option_fires_change_event_for_vanilla_js() -> anyhow::Result<()> {
    // Proves the JS script dispatches a real 'change' event that a vanilla
    // onchange handler observes — this is the seam Vue/React v-model hooks into.
    let server = BrowserUseMcpServer::new();
    let html = r#"
        <title>Select Change Event</title>
        <select id="s" onchange="document.body.dataset.changed = this.value">
            <option value="">Pick</option>
            <option value="us">United States</option>
            <option value="ca">Canada</option>
        </select>
    "#;
    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");
    let select_index = elements
        .iter()
        .find(|e| e["tag"] == "select")
        .and_then(|e| e["index"].as_i64())
        .expect("a <select> element should be indexed");

    server
        .call_browser_tool(call(
            "browser_select_option",
            json!({"index": select_index, "label": "Canada"}),
        ))
        .await?;

    let changed = server
        .actor()
        .evaluate("document.body.dataset.changed")
        .await?;
    assert_eq!(
        changed,
        json!("ca"),
        "onchange handler should have fired with the selected value"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn select_option_reports_available_options_on_no_match() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let html = r#"
        <title>Select No Match</title>
        <select id="s">
            <option value="us">United States</option>
            <option value="ca">Canada</option>
        </select>
    "#;
    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");
    let select_index = elements
        .iter()
        .find(|e| e["tag"] == "select")
        .and_then(|e| e["index"].as_i64())
        .expect("a <select> element should be indexed");

    let result = server
        .call_browser_tool(call(
            "browser_select_option",
            json!({"index": select_index, "value": "zz"}),
        ))
        .await?;
    let error_text = text_content(&result);
    assert!(
        result.is_error.unwrap_or(false),
        "no-match select_option should return a tool error, got: {result:?}"
    );
    assert!(
        error_text.contains("no matching option"),
        "error should explain no option matched: {error_text}"
    );
    assert!(
        error_text.contains("United States"),
        "error should list available options to help the caller retry: {error_text}"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn selector_map_detects_modern_interactive_elements_and_filters_hidden() -> anyhow::Result<()>
{
    let server = BrowserUseMcpServer::new();
    let html = r##"
            <title>Modern Selectors</title>
            <a id="semantic" href="/semantic-destination">Semantic Link</a>
            <div id="inline" onclick="document.body.dataset.inline = 'yes'">Inline Listener</div>
            <div id="listener">Registered Listener</div>
            <button id="transparent" style="opacity:0" onclick="document.body.dataset.hidden = 'opacity'">Transparent</button>
            <button id="gone" style="display:none" onclick="document.body.dataset.hidden = 'display'">Gone</button>
            <script>
                document.getElementById('listener').addEventListener('click', () => {
                    document.body.dataset.registered = 'yes';
                });
            </script>
        "##;

    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": format!("data:text/html,{html}")}),
        ))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");

    assert!(
        has_element(elements, "a", "Semantic Link"),
        "semantic links must remain in the selector map: {elements:?}"
    );
    assert!(
        has_element(elements, "div", "Inline Listener"),
        "div onclick elements must be detected: {elements:?}"
    );
    assert!(
        has_element(elements, "div", "Registered Listener"),
        "div addEventListener('click') elements must be detected: {elements:?}"
    );
    assert!(
        !has_element(elements, "button", "Transparent"),
        "opacity:0 elements must be hidden from selector map: {elements:?}"
    );
    assert!(
        !has_element(elements, "button", "Gone"),
        "display:none elements must be hidden from selector map: {elements:?}"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn selector_map_drops_button_fully_covered_by_opaque_modal() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let html = r#"
            <title>Modal Cover</title>
            <body style="margin:0">
              <button style="position:absolute;left:80px;top:80px;width:160px;height:50px;z-index:1" onclick="document.body.dataset.clicked='target'">Covered Target</button>
              <div id="modal" style="position:fixed;inset:0;background:rgb(0, 0, 0);opacity:1;z-index:9999"></div>
            </body>
        "#;

    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;

    let covered_state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let covered_elements = covered_state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");
    assert!(
        !has_element(covered_elements, "button", "Covered Target"),
        "fully covered button must be removed from selector map: {covered_elements:?}"
    );

    server
        .actor()
        .evaluate("document.getElementById('modal').remove()")
        .await?;

    let uncovered_state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let uncovered_elements = uncovered_state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");
    assert!(
        has_element(uncovered_elements, "button", "Covered Target"),
        "button must return to selector map after modal removal: {uncovered_elements:?}"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn selector_map_keeps_one_index_for_button_wrapping_icon_and_text() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let html = r#"
            <title>Wrapped Button</title>
            <button style="display:inline-flex;align-items:center;gap:4px;width:120px;height:44px">
              <svg width="16" height="16" aria-hidden="true"></svg>
              <span>Buy</span>
            </button>
        "#;

    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");
    let buy_elements = elements
        .iter()
        .filter(|element| element["text"] == "Buy")
        .collect::<Vec<_>>();

    assert_eq!(
        buy_elements.len(),
        1,
        "button with wrapped icon/text must produce one indexed element: {elements:?}"
    );
    assert_eq!(buy_elements[0]["tag"], "button");

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn selector_map_excludes_contained_tabbable_child_of_button() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let html = r#"
            <title>Contained Child</title>
            <button style="display:inline-block;width:180px;height:56px">
              <span tabindex="0" style="display:block;width:100%;height:100%">Nested Action</span>
            </button>
        "#;

    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");
    let nested_elements = elements
        .iter()
        .filter(|element| element["text"] == "Nested Action")
        .collect::<Vec<_>>();

    assert_eq!(
        nested_elements.len(),
        1,
        "contained tabbable child must be excluded in favor of parent button: {elements:?}"
    );
    assert_eq!(nested_elements[0]["tag"], "button");

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn selector_map_keeps_form_control_inside_link() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let html = r#"
            <title>Nested Form Control</title>
            <a href="/checkout" style="display:inline-block;padding:12px">
              Checkout
              <input value="Nested Control" style="display:block;width:160px;height:32px">
            </a>
        "#;

    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");

    assert!(
        has_element(elements, "input", "Nested Control"),
        "form control inside link must remain indexed: {elements:?}"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn bbox_filter_is_hierarchy_aware_not_all_pairs() -> anyhow::Result<()> {
    // A Bootstrap "stretched-link": an <a> geometrically covers the whole
    // card, but a sibling <button> is NOT its DOM descendant, so the button
    // must be kept (all-pairs geometry would wrongly drop it).
    let server = BrowserUseMcpServer::new();
    let html = r#"
            <title>Stretched Link</title>
            <div style="position:relative;width:300px;height:200px">
              <button style="position:absolute;left:20px;top:20px;width:120px;height:36px">Primary CTA</button>
              <a href="/card" style="position:absolute;left:0;top:0;width:300px;height:200px"></a>
            </div>
        "#;
    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;
    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("structured JSON");
    let elements = state["interactive_elements"].as_array().expect("array");
    assert!(
        has_element(elements, "button", "Primary CTA"),
        "sibling button must NOT be collapsed by a stretched-link sibling: {elements:?}"
    );
    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn bbox_filter_keeps_propagating_child_in_link() -> anyhow::Result<()> {
    // A <button> nested in an <a> is itself a propagating element, so Python's
    // exception rule keeps it indexed.
    let server = BrowserUseMcpServer::new();
    let html = r#"
            <title>Nested Button</title>
            <a href="/product" style="display:inline-block;width:200px;height:50px">
              <button style="width:180px;height:30px;margin:10px">Add to cart</button>
            </a>
        "#;
    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;
    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("structured JSON");
    let elements = state["interactive_elements"].as_array().expect("array");
    assert!(
        has_element(elements, "button", "Add to cart"),
        "a propagating button nested in a link must stay indexed: {elements:?}"
    );
    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn bbox_filter_does_not_propagate_role_link() -> anyhow::Result<()> {
    // <div role="link"> is intentionally NOT a propagating element (Python
    // has it commented out), so its tabbable child stays indexed.
    let server = BrowserUseMcpServer::new();
    let html = r#"
            <title>Role Link</title>
            <div role="link" style="display:block;width:200px;height:40px">
              <span tabindex="0" style="display:block;width:100%;height:100%">Details</span>
            </div>
        "#;
    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;
    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("structured JSON");
    let elements = state["interactive_elements"].as_array().expect("array");
    assert!(
        has_element(elements, "span", "Details"),
        "child of div[role=link] must not be collapsed: {elements:?}"
    );
    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn paint_order_drops_element_under_semi_transparent_overlay() -> anyhow::Result<()> {
    // opacity 0.85 (>= 0.8) + a non-transparent background is an occluder, so a
    // fully-covered button is dropped (Python's threshold, not 0.9).
    let server = BrowserUseMcpServer::new();
    let html = r#"
            <title>Semi Overlay</title>
            <body style="margin:0">
              <button style="position:absolute;left:0;top:0;width:120px;height:40px;z-index:1">Buy</button>
              <div style="position:absolute;left:0;top:0;width:120px;height:40px;background:#000;opacity:0.85;z-index:9"></div>
            </body>
        "#;
    server
        .call_browser_tool(call("browser_navigate", json!({"url": data_url(html)})))
        .await?;
    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("structured JSON");
    let elements = state["interactive_elements"].as_array().expect("array");
    assert!(
        !has_element(elements, "button", "Buy"),
        "button under a semi-transparent (opacity 0.85) overlay must be dropped: {elements:?}"
    );
    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn indexed_click_after_scroll_uses_viewport_normalized_coordinates() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    // NB: inline styles only — a data: URL treats '#' as a fragment delimiter,
    // so `<style>#id{}</style>` would truncate the page (id selectors need '#').
    let html = r#"<title>Scrolled Click</title><body style="margin:0"><div style="height:900px"></div><button style="display:block;width:180px;height:80px;margin-left:32px" onclick="document.body.dataset.clicked = 'target'">Scrolled Target</button></body>"#;

    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": format!("data:text/html,{html}")}),
        ))
        .await?;
    server
        .call_browser_tool(call("browser_scroll", json!({"direction": "down"})))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let target_index = indexed_element(
        state["interactive_elements"]
            .as_array()
            .expect("elements should be an array"),
        "button",
        "Scrolled Target",
    );

    server
        .call_browser_tool(call("browser_click", json!({"index": target_index})))
        .await?;

    let clicked = server
        .actor()
        .evaluate("document.body.dataset.clicked")
        .await?;
    assert_eq!(clicked, json!("target"));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(feature = "live-chrome")]
async fn concurrent_get_state_requests_share_one_browser_launch() -> anyhow::Result<()> {
    timeout(Duration::from_secs(20), async {
        let launch_count = Arc::new(AtomicUsize::new(0));
        let server = Arc::new(BrowserUseMcpServer::with_browser_launch_counter(
            launch_count.clone(),
        ));

        server
            .call_browser_tool(call(
                "browser_navigate",
                json!({"url": "data:text/html,<title>Concurrent</title><button>ready</button>"}),
            ))
            .await?;

        let mut tasks = JoinSet::new();
        for _ in 0..8 {
            let server = server.clone();
            tasks.spawn(async move {
                server
                    .call_browser_tool(call(
                        "browser_get_state",
                        json!({"include_screenshot": false}),
                    ))
                    .await
            });
        }

        while let Some(result) = tasks.join_next().await {
            let state = result??;
            assert!(
                state.structured_content.is_some(),
                "get_state should return structured JSON"
            );
        }

        assert_eq!(launch_count.load(Ordering::SeqCst), 1);
        Ok::<(), anyhow::Error>(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(feature = "live-chrome")]
async fn click_uses_cached_backend_node_id_after_dom_reorder() -> anyhow::Result<()> {
    timeout(Duration::from_secs(20), async {
            let server = BrowserUseMcpServer::new();
            let html = r#"
                <title>Stable Click</title>
                <main id="buttons">
                  <button id="first" onclick="document.body.dataset.clicked='first'">First</button>
                  <button id="second" onclick="document.body.dataset.clicked='second'">Second</button>
                </main>
                <script>
                  window.reorderButtons = () => {
                    const buttons = document.getElementById('buttons');
                    buttons.insertBefore(document.getElementById('second'), document.getElementById('first'));
                  };
                </script>
            "#;

            server
                .call_browser_tool(call(
                    "browser_navigate",
                    json!({"url": format!("data:text/html,{html}")}),
                ))
                .await?;

            let state = server
                .call_browser_tool(call("browser_get_state", json!({})))
                .await?
                .structured_content
                .expect("browser_get_state should return structured JSON");
            let first_index = indexed_element(
                state["interactive_elements"].as_array().expect("elements should be an array"),
                "button",
                "First",
            );

            server
                .call_browser_tool(call(
                    "browser_get_html",
                    json!({"selector": "body"}),
                ))
                .await?;
            server
                .actor()
                .evaluate("window.reorderButtons()")
                .await?;

            server
                .call_browser_tool(call("browser_click", json!({"index": first_index})))
                .await?;

            let html = text_content(
                &server
                    .call_browser_tool(call("browser_get_html", json!({"selector": "body"})))
                    .await?,
            )
            .to_owned();
            assert!(html.contains("data-clicked=\"first\""), "{html}");
            assert!(!html.contains("data-clicked=\"second\""), "{html}");

            Ok::<(), anyhow::Error>(())
        })
        .await?
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn coordinate_only_click_flips_positioned_button_state() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();

    server
            .call_browser_tool(call(
                "browser_navigate",
                json!({"url": "data:text/html,<title>Coordinate Click</title><button id=b style='position:absolute;left:40px;top:50px;width:80px;height:40px' onclick='this.dataset.clicked=\"yes\"'>Hit</button>"}),
            ))
            .await?;

    let result = server
        .call_browser_tool(call(
            "browser_click",
            json!({"coordinate_x": 80, "coordinate_y": 70}),
        ))
        .await?;
    assert_eq!(text_content(&result), "Clicked at coordinates (80, 70)");

    let clicked = server
        .actor()
        .evaluate("document.getElementById('b').dataset.clicked")
        .await?;
    assert_eq!(clicked, json!("yes"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn new_tab_click_on_link_opens_resolved_url() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let host = page_events::serve(&[("/base/next/page.html", "", "200 OK", "<title>Next</title>")])
        .await?;

    server
            .call_browser_tool(call(
                "browser_navigate",
                json!({"url": format!("data:text/html,<base href='{host}/base/index.html'><title>Links</title><a href='next/page.html'>Next</a>")}),
            ))
            .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let link_index = indexed_element(
        state["interactive_elements"]
            .as_array()
            .expect("elements should be an array"),
        "a",
        "Next",
    );

    let result = server
        .call_browser_tool(call(
            "browser_click",
            json!({"index": link_index, "new_tab": true}),
        ))
        .await?;
    assert_eq!(
        text_content(&result),
        format!("Clicked element 0 and opened in new tab {}...", &host[..20])
    );

    let tabs = server
        .call_browser_tool(call("browser_list_tabs", json!({})))
        .await?;
    let tabs: Value = serde_json::from_str(text_content(&tabs))?;
    let tabs = tabs.as_array().expect("tabs should be an array");
    assert_eq!(tabs.len(), 2);
    assert!(tabs.iter().any(|tab| tab["url"]
        .as_str()
        .is_some_and(|url| url == format!("{host}/base/next/page.html"))));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn typing_replaces_prefilled_value_and_masks_email_result() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();

    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": "data:text/html,<title>Typing</title><input id=i value='old value'>"}),
        ))
        .await?;
    let input_index = input_index(&server).await?;

    let result = server
        .call_browser_tool(call(
            "browser_type",
            json!({"index": input_index, "text": "person@example.com"}),
        ))
        .await?;
    assert_eq!(text_content(&result), "Typed <email> into element 0");

    let value = server
        .actor()
        .evaluate("document.getElementById('i').value")
        .await?;
    assert_eq!(value, json!("person@example.com"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn clearing_uses_native_setter_so_react_controlled_inputs_actually_clear(
) -> anyhow::Result<()> {
    // React patches the INSTANCE value setter to track values. A plain
    // `el.value = ''` therefore goes through React's setter, its tracker concludes
    // nothing changed, the input event is ignored, and a controlled component keeps
    // the old text -- a silent no-op clear. The page below reproduces that exactly:
    // an instance-level setter that swallows the write. Only a clear that goes
    // through HTMLInputElement.prototype's native setter gets past it.
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": "data:text/html,<title>Controlled</title><input id=i value='old value'><script>const el=document.getElementById('i');const p=Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value');Object.defineProperty(el,'value',{configurable:true,get(){return p.get.call(this)},set(v){if(v==='')return;p.set.call(this,v)}})</script>"}),
        ))
        .await?;
    let input_index = input_index(&server).await?;

    server
        .call_browser_tool(call(
            "browser_type",
            json!({"index": input_index, "text": ""}),
        ))
        .await?;

    let value = server
        .actor()
        .evaluate("document.getElementById('i').value")
        .await?;
    assert_eq!(
        value,
        json!(""),
        "clear must bypass the patched instance setter via the prototype's native setter"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn typing_empty_text_clears_prefilled_input() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();

    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": "data:text/html,<title>Clear</title><input id=i value='old value'>"}),
        ))
        .await?;
    let input_index = input_index(&server).await?;

    let result = server
        .call_browser_tool(call(
            "browser_type",
            json!({"index": input_index, "text": ""}),
        ))
        .await?;
    assert_eq!(text_content(&result), "Typed '' into element 0");

    let value = server
        .actor()
        .evaluate("document.getElementById('i').value")
        .await?;
    assert_eq!(value, json!(""));

    Ok(())
}

/// A pre-filled input pinned to the top-left corner, so a fixed viewport
/// coordinate reliably lands inside it without reading the DOM first — which is
/// the whole point of coordinate mode.
#[cfg(feature = "live-chrome")]
const COORDINATE_INPUT_PAGE: &str = "<title>Coords</title><input id=i value='old value' \
     style='position:fixed;left:0;top:0;width:300px;height:60px;font-size:20px;margin:0'>";

#[cfg(feature = "live-chrome")]
async fn open_coordinate_input_page(server: &BrowserUseMcpServer) -> anyhow::Result<()> {
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url(COORDINATE_INPUT_PAGE)}),
        ))
        .await?;
    Ok(())
}

#[cfg(feature = "live-chrome")]
async fn input_value(server: &BrowserUseMcpServer) -> anyhow::Result<Value> {
    server
        .actor()
        .evaluate("document.getElementById('i').value")
        .await
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn typing_at_coordinates_replaces_prefilled_value() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    open_coordinate_input_page(&server).await?;

    let result = server
        .call_browser_tool(call(
            "browser_type",
            json!({"coordinate_x": 150, "coordinate_y": 30, "text": "Alex"}),
        ))
        .await?;
    assert_eq!(
        text_content(&result),
        "Typed 'Alex' at coordinates (150, 30)"
    );

    assert_eq!(
        input_value(&server).await?,
        json!("Alex"),
        "coordinate typing must replace the existing value, not append to it"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn typing_empty_text_at_coordinates_clears_prefilled_input() -> anyhow::Result<()> {
    // The tool contract says text="" clears the field. Coordinate mode has no DOM
    // node to reset, so it has to get there with select-all + Backspace; a
    // select-all that is never followed by a delete leaves the old text in place.
    let server = BrowserUseMcpServer::new();
    open_coordinate_input_page(&server).await?;

    server
        .call_browser_tool(call(
            "browser_type",
            json!({"coordinate_x": 150, "coordinate_y": 30, "text": ""}),
        ))
        .await?;

    assert_eq!(
        input_value(&server).await?,
        json!(""),
        "text=\"\" must clear the field, matching the index-mode contract"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn typing_at_coordinates_masks_an_email_in_the_result() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    open_coordinate_input_page(&server).await?;

    let result = server
        .call_browser_tool(call(
            "browser_type",
            json!({"coordinate_x": 150, "coordinate_y": 30, "text": "person@example.com"}),
        ))
        .await?;
    assert_eq!(
        text_content(&result),
        "Typed <email> at coordinates (150, 30)"
    );
    assert_eq!(input_value(&server).await?, json!("person@example.com"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn pasting_at_coordinates_replaces_prefilled_value() -> anyhow::Result<()> {
    // Pasting into an already-filled field must not concatenate: a doubled value
    // reads like an application bug but is entirely self-inflicted.
    //
    // Served over loopback rather than a data: URL because the clipboard API needs
    // a secure context, and 127.0.0.1 counts as one.
    let page = MockHttpServer::spawn_html(COORDINATE_INPUT_PAGE).await?;
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call("browser_navigate", json!({"url": page.base_url()})))
        .await?;

    let result = server
        .call_browser_tool(call(
            "browser_paste_at_coordinates",
            json!({"coordinate_x": 150, "coordinate_y": 30, "text": "@mushqa_en"}),
        ))
        .await?;
    assert_eq!(
        text_content(&result),
        "Pasted '@mushqa_en' at coordinates (150, 30)"
    );

    assert_eq!(input_value(&server).await?, json!("@mushqa_en"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn typing_rejects_an_index_combined_with_coordinates() -> anyhow::Result<()> {
    // Mixing the two modes used to type at the coordinates and ignore the index
    // without saying so.
    let server = BrowserUseMcpServer::new();
    open_coordinate_input_page(&server).await?;

    let error = server
        .call_browser_tool(call(
            "browser_type",
            json!({"index": 0, "coordinate_x": 150, "coordinate_y": 30, "text": "x"}),
        ))
        .await
        .expect_err("index plus coordinates is ambiguous and must be rejected");
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(
        input_value(&server).await?,
        json!("old value"),
        "a rejected call must not have typed anywhere"
    );

    // One stray coordinate with an index is the same mistake.
    let error = server
        .call_browser_tool(call(
            "browser_type",
            json!({"index": 0, "coordinate_x": 150, "text": "x"}),
        ))
        .await
        .expect_err("a stray coordinate next to an index must be rejected");
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn pasting_without_a_secure_context_explains_the_requirement() -> anyhow::Result<()> {
    // navigator.clipboard is undefined outside a secure context. Without this
    // check the failure surfaced as "Cannot read properties of undefined", which
    // says nothing about what to do instead.
    let server = BrowserUseMcpServer::new();
    open_coordinate_input_page(&server).await?;

    let result = server
        .call_browser_tool(call(
            "browser_paste_at_coordinates",
            json!({"coordinate_x": 150, "coordinate_y": 30, "text": "@mushqa_en"}),
        ))
        .await?;

    assert!(result.is_error.unwrap_or(false));
    let message = text_content(&result);
    assert!(
        message.contains("secure context") && message.contains("browser_type"),
        "the error should name the cause and the alternative: {message}"
    );

    // The clipboard is staged before the field is cleared, so a paste that cannot
    // work must not leave the field wiped.
    assert_eq!(
        input_value(&server).await?,
        json!("old value"),
        "a failed paste must leave the field as it found it"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn pasting_leaves_no_pasted_text_or_clipboard_grant_behind() -> anyhow::Result<()> {
    // The pasted text may be a credential, and the clipboard permission was
    // granted to the page's origin only for the length of the call.
    let page = MockHttpServer::spawn_html(COORDINATE_INPUT_PAGE).await?;
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call("browser_navigate", json!({"url": page.base_url()})))
        .await?;

    server
        .call_browser_tool(call(
            "browser_paste_at_coordinates",
            json!({"coordinate_x": 150, "coordinate_y": 30, "text": "s3cret-token"}),
        ))
        .await?;
    assert_eq!(input_value(&server).await?, json!("s3cret-token"));

    let clipboard = server
        .call_browser_tool(call("browser_read_clipboard", json!({})))
        .await;
    if let Ok(result) = clipboard {
        assert!(
            !text_content(&result).contains("s3cret-token"),
            "the pasted text must not stay on the clipboard: {}",
            text_content(&result)
        );
    }

    let permission = server
        .actor()
        .evaluate(
            "navigator.permissions.query({name: 'clipboard-read'}).then(status => status.state)",
        )
        .await?;
    assert_eq!(
        permission,
        json!("prompt"),
        "clipboard-read must not stay granted after the paste"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn press_key_reaches_the_focused_element() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url(
                "<title>Keys</title><input id=i style='position:fixed;left:0;top:0;width:300px;height:60px;margin:0'>\
                 <script>window.keys=[];document.addEventListener('keydown',e=>window.keys.push(e.key+'/'+e.code))</script>"
            )}),
        ))
        .await?;
    server
        .call_browser_tool(call(
            "browser_click",
            json!({"coordinate_x": 150, "coordinate_y": 30}),
        ))
        .await?;

    let result = server
        .call_browser_tool(call("browser_press_key", json!({"key": "Enter"})))
        .await?;
    assert_eq!(text_content(&result), "Pressed Enter");

    let keys = server.actor().evaluate("window.keys.join(',')").await?;
    assert_eq!(keys, json!("Enter/Enter"));

    Ok(())
}

#[cfg(feature = "live-chrome")]
async fn click_coordinate_input(server: &BrowserUseMcpServer) -> anyhow::Result<()> {
    server
        .call_browser_tool(call(
            "browser_click",
            json!({"coordinate_x": 150, "coordinate_y": 30}),
        ))
        .await?;
    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn press_key_accelerators_run_their_editing_command() -> anyhow::Result<()> {
    // A synthetic Control/Meta shortcut is a silent no-op unless the editing
    // command rides along, and the tool used to report success either way. The
    // field's resulting value is the only honest check.
    let server = BrowserUseMcpServer::new();
    open_coordinate_input_page(&server).await?;
    click_coordinate_input(&server).await?;

    server
        .call_browser_tool(call("browser_press_key", json!({"key": "Control+a"})))
        .await?;
    server
        .call_browser_tool(call("browser_press_key", json!({"key": "Backspace"})))
        .await?;

    assert_eq!(
        input_value(&server).await?,
        json!(""),
        "Control+a then Backspace must empty the field"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn press_key_enter_submits_the_form() -> anyhow::Result<()> {
    // Implicit submission is driven by the `keypress` that only a key event
    // carrying text raises; a bare keydown/keyup pair never submits.
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url(
                "<title>Form</title>\
                 <form onsubmit=\"document.title='submitted';return false\">\
                 <input id=i style='position:fixed;left:0;top:0;width:300px;height:60px;margin:0'></form>"
            )}),
        ))
        .await?;
    click_coordinate_input(&server).await?;

    server
        .call_browser_tool(call("browser_press_key", json!({"key": "Enter"})))
        .await?;

    let title = server.actor().evaluate("document.title").await?;
    assert_eq!(title, json!("submitted"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn press_key_navigation_keys_move_and_delete() -> anyhow::Result<()> {
    // Home and Delete have no entry in a small key table, which left them without
    // a virtual key code and therefore inert.
    let server = BrowserUseMcpServer::new();
    open_coordinate_input_page(&server).await?;
    click_coordinate_input(&server).await?;

    for key in ["Home", "Delete"] {
        server
            .call_browser_tool(call("browser_press_key", json!({"key": key})))
            .await?;
    }

    assert_eq!(
        input_value(&server).await?,
        json!("ld value"),
        "Home then Delete must remove the first character of 'old value'"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn press_key_printable_character_is_inserted() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    open_coordinate_input_page(&server).await?;
    click_coordinate_input(&server).await?;

    for key in ["Control+a", "Shift+h", "i"] {
        server
            .call_browser_tool(call("browser_press_key", json!({"key": key})))
            .await?;
    }

    assert_eq!(input_value(&server).await?, json!("Hi"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn press_key_sends_side_specific_modifier_codes() -> anyhow::Result<()> {
    // `event.code` for a modifier is side-specific ("MetaLeft", never "Meta").
    // Pages that key off event.code see nothing if the bare name is sent.
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url(
                "<title>Modifiers</title>\
                 <script>window.codes=[];document.addEventListener('keydown',e=>window.codes.push(e.code))</script>"
            )}),
        ))
        .await?;

    server
        .call_browser_tool(call("browser_press_key", json!({"key": "Meta+a"})))
        .await?;

    let codes = server.actor().evaluate("window.codes.join(',')").await?;
    assert_eq!(codes, json!("MetaLeft,KeyA"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn press_key_rejects_an_unrecognised_modifier() -> anyhow::Result<()> {
    // An unknown modifier used to contribute a zero bit, so the combo degraded to
    // a plain keypress and the tool reported success for a no-op.
    let server = BrowserUseMcpServer::new();
    open_coordinate_input_page(&server).await?;

    let result = server
        .call_browser_tool(call("browser_press_key", json!({"key": "Hyper+v"})))
        .await?;

    assert!(
        result.is_error.unwrap_or(false),
        "an unrecognised modifier must be reported, not silently ignored: {result:?}"
    );
    assert!(text_content(&result).contains("browser_press_key failed"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn press_key_accepts_common_modifier_spellings() -> anyhow::Result<()> {
    // "Ctrl" and "Cmd" are the spellings a caller reaches for first; treating them
    // as aliases beats rejecting them on a technicality.
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url(
                "<title>Aliases</title>\
                 <script>window.seen=[];document.addEventListener('keydown',e=>{if(e.key==='a')window.seen.push([e.ctrlKey,e.metaKey].join('/'))})</script>"
            )}),
        ))
        .await?;

    server
        .call_browser_tool(call("browser_press_key", json!({"key": "Ctrl+a"})))
        .await?;
    server
        .call_browser_tool(call("browser_press_key", json!({"key": "Cmd+a"})))
        .await?;

    let seen = server.actor().evaluate("window.seen.join(',')").await?;
    assert_eq!(seen, json!("true/false,false/true"));

    Ok(())
}

/// Every field here is filled or toggled by JavaScript *after* parsing, so the
/// static `value`/`checked` attributes stay stale. That is the situation the
/// agent used to misread as an empty form (upstream #5647).
#[cfg(feature = "live-chrome")]
const PREFILLED_FORM_PAGE: &str = r#"<title>Prefilled</title>
    <input id=name placeholder="Your name">
    <textarea id=notes placeholder="Your notes"></textarea>
    <input id=secret type=password placeholder="Your password">
    <input id=otp autocomplete=one-time-code placeholder="One time code">
    <input id=card autocomplete=cc-number placeholder="Card number">
    <input id=billcard autocomplete="billing cc-number" placeholder="Billing card">
    <input id=sectotp autocomplete="section-pay shipping one-time-code" placeholder="Section code">
    <input id=curpw autocomplete=current-password placeholder="Current password">
    <input id=newpw autocomplete=new-password placeholder="New password">
    <input id=revealed type=text name=login_password placeholder="Revealed password">
    <textarea id=essay placeholder="Essay"></textarea>
    <input id=agree type=checkbox aria-label="Agree" checked>
    <input id=news type=checkbox aria-label="Newsletter">
    <script>
        document.getElementById('name').value = 'Ada Lovelace';
        document.getElementById('notes').value = 'call back tuesday';
        document.getElementById('secret').value = 'hunter2';
        document.getElementById('otp').value = '493021';
        document.getElementById('card').value = '4242424242424242';
        document.getElementById('billcard').value = '5555444433331111';
        document.getElementById('sectotp').value = '880011';
        document.getElementById('curpw').value = 'swordfish';
        document.getElementById('newpw').value = 'trombone';
        document.getElementById('revealed').value = 'correct-horse';
        document.getElementById('essay').value = 'a'.repeat(500);
        document.getElementById('agree').checked = false;
        document.getElementById('news').checked = true;
    </script>"#;

#[cfg(feature = "live-chrome")]
fn element_by_text<'a>(elements: &'a [Value], text: &str) -> &'a Value {
    elements
        .iter()
        .find(|element| element["text"] == text)
        .unwrap_or_else(|| panic!("no indexed element labelled {text:?} in {elements:?}"))
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn get_state_reports_live_input_values_and_checked_state() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url(PREFILLED_FORM_PAGE)}),
        ))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");

    assert_eq!(
        element_by_text(elements, "Your name")["value"],
        json!("Ada Lovelace"),
        "a JS-filled input must report the value it actually holds: {elements:?}"
    );
    assert_eq!(
        element_by_text(elements, "Your notes")["value"],
        json!("call back tuesday"),
        "textarea live values come from the snapshot's textValue: {elements:?}"
    );

    let essay = element_by_text(elements, "Essay")["value"]
        .as_str()
        .expect("a long textarea value is still reported, capped");
    assert!(
        essay.chars().count() <= 201 && essay.ends_with('…'),
        "a 500-char value must be capped and marked, got {} chars",
        essay.chars().count()
    );

    assert_eq!(
        element_by_text(elements, "Newsletter")["checked"],
        json!(true),
        "a checkbox checked by JS must report checked: {elements:?}"
    );
    assert_eq!(
        element_by_text(elements, "Agree")["checked"],
        json!(false),
        "live unchecked state must win over the stale checked attribute: {elements:?}"
    );

    // Only the two state fields that mean something for a given control are
    // reported. A text field carrying `checked: false`, or a checkbox carrying the
    // literal `value: "on"` every checkbox has, is noise the caller has to learn
    // to ignore.
    assert_eq!(
        element_by_text(elements, "Your name")["checked"],
        Value::Null,
        "a text input has no checked state: {elements:?}"
    );
    assert_eq!(
        element_by_text(elements, "Newsletter")["value"],
        Value::Null,
        "a checkbox reports state through checked, not its default value: {elements:?}"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn get_state_never_exposes_sensitive_live_values() -> anyhow::Result<()> {
    // Passwords, one-time codes, and card numbers must not reach the caller or a
    // log through the snapshot, so they are dropped before being stored at all.
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url(PREFILLED_FORM_PAGE)}),
        ))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");

    for label in [
        "Your password",
        "One time code",
        "Card number",
        // `autocomplete` is a token list; these are the shapes a `starts_with`
        // on the whole attribute misses.
        "Billing card",
        "Section code",
        "Current password",
        "New password",
        // A reveal toggle flips `type` to text, leaving only the name.
        "Revealed password",
    ] {
        assert_eq!(
            element_by_text(elements, label)["value"],
            Value::Null,
            "{label} must not carry a live value: {elements:?}"
        );
    }

    let serialized = serde_json::to_string(&state)?;
    for secret in [
        "hunter2",
        "493021",
        "4242424242424242",
        "5555444433331111",
        "880011",
        "swordfish",
        "trombone",
        "correct-horse",
    ] {
        assert!(
            !serialized.contains(secret),
            "{secret} leaked into browser_get_state: {serialized}"
        );
    }

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn get_state_labels_an_icon_only_control_from_its_child_image() -> anyhow::Result<()> {
    // An icon-only button has no text of its own. Without reaching into the child
    // <img> the model sees a blank label and cannot tell two icons apart.
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url(
                "<title>Icons</title>\
                 <button id=del><img src='/icons/trash.png' alt='Delete item' width=32 height=32></button>\
                 <button id=fav><img src='/icons/star-outline.png' width=32 height=32></button>"
            )}),
        ))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements should be an array");

    assert!(
        elements.iter().any(|element| element["tag"] == "button"
            && element["text"]
                .as_str()
                .is_some_and(|text| text.contains("Delete item") && text.contains("trash.png"))),
        "a button wrapping <img alt> must keep both the alt label and image context: {elements:?}"
    );

    // With no alt to borrow, the image's file name is still better than nothing.
    let starred = elements
        .iter()
        .find(|element| {
            element["tag"] == "button"
                && element["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("star-outline.png"))
        })
        .is_some();
    assert!(
        starred,
        "an icon button without alt should fall back to the image file name: {elements:?}"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn unknown_tool_is_reported_as_an_error() -> anyhow::Result<()> {
    // Upstream's contract (afbc714a6): an unknown tool must never come back as a
    // successful result. This fork reports it as a protocol error instead of an
    // is_error result, which is likewise never mistaken for success.
    let server = BrowserUseMcpServer::new();

    let error = server
        .call_browser_tool(call("does_not_exist", json!({})))
        .await
        .expect_err("an unknown tool must not return a successful result");

    assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND);
    assert!(
        error.message.contains("Unknown tool: does_not_exist"),
        "the error should name the tool: {}",
        error.message
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn press_key_treats_a_lone_plus_as_a_key_not_a_combo() -> anyhow::Result<()> {
    // Upstream 0a6e427c6/2b56dc8f5: "+" is the key itself, and "Shift++" is
    // Shift plus the "+" key. Splitting naively on "+" yields an empty key name.
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url(
                "<title>Plus</title>\
                 <script>window.seen=[];document.addEventListener('keydown',e=>window.seen.push(e.key+(e.shiftKey?'/shift':'')))</script>"
            )}),
        ))
        .await?;

    server
        .call_browser_tool(call("browser_press_key", json!({"key": "+"})))
        .await?;
    server
        .call_browser_tool(call("browser_press_key", json!({"key": "Shift++"})))
        .await?;

    let seen = server.actor().evaluate("window.seen.join(',')").await?;
    // A lone "+" brings its Shift along, as on a US keyboard.
    assert_eq!(seen, json!("+/shift,Shift/shift,+/shift"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn typing_fills_native_date_and_time_inputs() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url(
                "<title>Native values</title>\
                 <input id=date type=date aria-label=date>\
                 <input id=time type=time aria-label=time>\
                 <input id=datetime type=datetime-local aria-label=datetime>\
                 <input id=month type=month aria-label=month>\
                 <input id=week type=week aria-label=week>"
            )}),
        ))
        .await?;
    for (label, expected) in [
        ("date", "2026-10-25"),
        ("time", "14:35"),
        ("datetime", "2026-10-25T14:35"),
        ("month", "2026-10"),
        ("week", "2026-W43"),
    ] {
        let state = server
            .call_browser_tool(call("browser_get_state", json!({})))
            .await?
            .structured_content
            .expect("state");
        let element = state["interactive_elements"]
            .as_array()
            .expect("elements")
            .iter()
            .find(|element| element["text"] == label)
            .unwrap_or_else(|| panic!("missing {label}: {state}"));
        let result = server
            .call_browser_tool(call(
                "browser_type",
                json!({"index": element["index"], "text": expected}),
            ))
            .await?;
        assert!(
            !result.is_error.unwrap_or(false),
            "{label}: {}",
            text_content(&result)
        );
        assert_eq!(
            server
                .actor()
                .evaluate(&format!("document.getElementById('{label}').value"))
                .await?,
            json!(expected),
            "{label}"
        );
    }
    server
        .call_browser_tool(call("browser_close_all", json!({})))
        .await?;
    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn selecting_a_disabled_option_keeps_the_existing_value() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    server.call_browser_tool(call("browser_navigate", json!({"url": data_url(
        "<title>Disabled options</title><select id=choice aria-label=Choice>\
         <option value=a>A</option><optgroup label=Blocked disabled><option value=b>B</option></optgroup>\
         <option value=c disabled>C</option></select>"
    )}))).await?;
    for value in ["b", "c"] {
        let state = server
            .call_browser_tool(call("browser_get_state", json!({})))
            .await?
            .structured_content
            .expect("state");
        let element = state["interactive_elements"]
            .as_array()
            .expect("elements")
            .iter()
            .find(|element| element["tag"] == "select")
            .expect("select");
        let result = server
            .call_browser_tool(call(
                "browser_select_option",
                json!({"index": element["index"], "value": value}),
            ))
            .await?;
        assert!(
            result.is_error.unwrap_or(false),
            "a disabled option must fail before changing the form"
        );
        assert_eq!(
            server
                .actor()
                .evaluate("document.getElementById('choice').value")
                .await?,
            json!("a")
        );
    }
    server
        .call_browser_tool(call("browser_close_all", json!({})))
        .await?;
    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn failing_navigate_returns_tool_error_not_transport_error() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();

    let result = server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": "http://127.0.0.1:9/unreachable"}),
        ))
        .await
        .expect("browser failure should be an MCP tool error, not ErrorData");

    assert!(
        result.is_error.unwrap_or(false),
        "recoverable browser failure should set is_error=true: {result:?}"
    );
    assert!(text_content(&result).contains("browser_navigate failed"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn extract_content_posts_chat_request_and_returns_framed_answer() -> anyhow::Result<()> {
    let _env_lock = LLM_ENV_LOCK.lock().await;
    let llm_server = MockHttpServer::spawn_json(
        // Responses-API shape: that is what the client now posts by default.
        serde_json::json!({
            "id": "resp-test",
            "object": "response",
            "status": "completed",
            "output": [
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "Alpha is the useful fact."}]
                }
            ]
        })
        .to_string(),
    )
    .await?;
    let page_server = MockHttpServer::spawn_html(
        r#"
            <html>
              <head>
                <title>Extract Fixture</title>
                <style>.noise { display: none; }</style>
                <script>window.noise = true;</script>
              </head>
              <body>
                <nav>Navigation noise</nav>
                <main>
                  <h1>Alpha</h1>
                  <p>Alpha is the useful fact.</p>
                  <a href="/details">Details</a>
                </main>
              </body>
            </html>
            "#,
    )
    .await?;
    let _env = EnvGuard::set_many(&[
        ("BROWSER_USE_LLM_API_KEY", "test-key"),
        ("BROWSER_USE_LLM_BASE_URL", &llm_server.base_url()),
        ("BROWSER_USE_LLM_MODEL", "test-model"),
        ("BROWSER_USE_LLM_API", "openai-responses"),
        (
            "BROWSER_USE_ENV_FILE",
            "/nonexistent/browser-use-test-isolation.env",
        ),
    ]);
    let server = BrowserUseMcpServer::new();

    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": format!("{}/data", page_server.base_url())}),
        ))
        .await?;

    let result = server
        .call_browser_tool(call(
            "browser_extract_content",
            json!({"query": "What is Alpha?", "extract_links": true}),
        ))
        .await?;

    assert_eq!(
            text_content(&result),
            format!(
                "<url>{}/data</url>\n<query>What is Alpha?</query>\n<result>Alpha is the useful fact.</result>",
                page_server.base_url()
            )
        );
    let request = llm_server.received_request().await?;
    assert_eq!(
        request.path, "/responses",
        "OpenAI-style calls use the Responses API at the configured bare-host route"
    );
    assert_eq!(
        request.header("authorization"),
        Some("Bearer test-key"),
        "LLM client should use BROWSER_USE_LLM_API_KEY as bearer auth"
    );
    assert!(
        !request
            .header("user-agent")
            .unwrap_or_default()
            .contains("OpenAI"),
        "default reqwest user-agent must not pretend to be OpenAI"
    );

    let body: Value = serde_json::from_slice(&request.body)?;
    assert_eq!(body["model"], "test-model");
    assert_eq!(body["input"][0]["role"], "system");
    assert_eq!(body["input"][1]["role"], "user");
    assert!(body.get("temperature").is_none(), "unset, so not sent");
    assert_eq!(body["store"], false, "page text must not be kept");
    let user_prompt = body["input"][1]["content"][0]["text"]
        .as_str()
        .expect("user input part should carry text");
    assert!(user_prompt.contains("<query>\nWhat is Alpha?\n</query>"));
    assert!(user_prompt.contains("<webpage_content>"));
    assert!(user_prompt.contains("Alpha is the useful fact."));
    assert!(user_prompt.contains("[Details]("));
    assert!(!user_prompt.contains("Navigation noise"));
    assert!(!user_prompt.contains("window.noise"));

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn missing_llm_credentials_are_a_tool_error_with_the_reason() -> anyhow::Result<()> {
    // The failure this pins: a host (ZCode) registers the server without any
    // LLM env, the model calls browser_extract_content, and the old code
    // returned a bare protocol error whose actionable message ("no LLM
    // credentials: set OPENAI_API_KEY …") was invisible to the caller.
    let _env_lock = LLM_ENV_LOCK.lock().await;
    // Blank the variables actually read since the 2026-08-27 config redesign,
    // and point BROWSER_USE_ENV_FILE at a path that cannot exist so the
    // developer's real ~/.config/browser-use/.env cannot satisfy the config and
    // turn this into a live LLM call.
    let _env = EnvGuard::blank_many(&[
        "BROWSER_USE_LLM_BASE_URL",
        "BROWSER_USE_LLM_API_KEY",
        "BROWSER_USE_LLM_MODEL",
        "BROWSER_USE_LLM_API",
    ]);
    let _env_file = EnvGuard::set_many(&[(
        "BROWSER_USE_ENV_FILE",
        "/nonexistent/browser-use-test-isolation.env",
    )]);
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": "data:text/html,<title>No LLM</title><h1>x</h1>"}),
        ))
        .await?;

    let extract = server
        .call_browser_tool(call(
            "browser_extract_content",
            json!({"query": "anything"}),
        ))
        .await
        .expect("missing credentials must be a tool error, not ErrorData");
    assert!(
        extract.is_error.unwrap_or(false),
        "missing credentials should set is_error=true: {extract:?}"
    );
    let extract_text = text_content(&extract).to_owned();
    assert!(
        extract_text.contains("browser_extract_content failed"),
        "error should name the tool: {extract_text}"
    );
    assert!(
        extract_text.contains("no LLM credentials"),
        "error should state the actionable cause: {extract_text}"
    );

    let retry = server
        .call_browser_tool(call(
            "retry_with_browser_use_agent",
            json!({"task": "do anything", "max_steps": 1}),
        ))
        .await
        .expect("missing credentials must be a tool error, not ErrorData");
    assert!(
        retry.is_error.unwrap_or(false),
        "missing credentials should set is_error=true: {retry:?}"
    );
    assert!(
        text_content(&retry).contains("no LLM credentials"),
        "error should state the actionable cause: {}",
        text_content(&retry)
    );

    Ok(())
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn navigate_enforces_allowed_domains_policy() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    server
        .actor()
        .set_policy(bu_actor::BrowserUrlPolicy {
            allowed_domains: vec!["example.com".to_owned()],
            ..Default::default()
        })
        .await?;

    // data: URLs are always allowed.
    let allowed = server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": data_url("<title>ok</title>")}),
        ))
        .await?;
    assert!(
        !allowed.is_error.unwrap_or(false),
        "data URL must be allowed under the policy: {allowed:?}"
    );

    // An off-allowlist URL is blocked before any navigation happens.
    let blocked = server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": "https://evil.example.org/"}),
        ))
        .await?;
    assert!(
        blocked.is_error.unwrap_or(false),
        "off-domain navigation must be blocked: {blocked:?}"
    );
    assert!(
        text_content(&blocked).contains("security policy"),
        "block message should mention the policy: {blocked:?}"
    );
    let hostless = server
        .call_browser_tool(call("browser_navigate", json!({"url": "example.com"})))
        .await?;
    assert_eq!(
        text_content(&hostless),
        "browser_navigate failed: \"example.com\" is not a full URL: start it with https:// (or http://)"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn guard_resets_active_page_that_became_disallowed() -> anyhow::Result<()> {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        thread,
        time::Duration,
    };

    // A local HTTP server so the active tab lands on a real (non-data) URL
    // that a policy can then disallow — simulating a page reached by a
    // click/JS navigation that bypassed the navigate pre-check.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let url = format!("http://{}/", listener.local_addr()?);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let server = thread::spawn(move || {
        while !stop_thread.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    let mut buffer = [0u8; 1024];
                    let _ = stream.read(&mut buffer);
                    let body = "<title>local</title><h1>local page</h1>";
                    let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                }
                Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let mcp = BrowserUseMcpServer::new();
    // No policy yet: navigate to the local page (allowed) so it becomes active.
    mcp.call_browser_tool(call("browser_navigate", json!({ "url": url })))
        .await?;

    // Now restrict to example.com — the active 127.0.0.1 page is disallowed.
    mcp.actor()
        .set_policy(bu_actor::BrowserUrlPolicy {
            allowed_domains: vec!["example.com".to_owned()],
            ..Default::default()
        })
        .await?;

    // The triggering observation must fail; resetting does not resume it.
    let denied = mcp
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?;
    assert!(denied.is_error.unwrap_or(false));
    // A subsequent explicit observation sees the reset blank page.
    let state = mcp
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    assert_eq!(
        state["url"], "about:blank",
        "guard_active_url must reset a disallowed active page: {state:?}"
    );

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
    Ok(())
}

#[cfg(feature = "live-chrome")]
fn call(name: &'static str, arguments: Value) -> CallToolRequestParams {
    let Value::Object(arguments) = arguments else {
        unreachable!("test arguments are object literals")
    };

    CallToolRequestParams::new(name).with_arguments(Map::from_iter(arguments))
}

fn text_content(result: &rmcp::model::CallToolResult) -> &str {
    match result.content.first() {
        Some(rmcp::model::ContentBlock::Text(text)) => text.text.as_str(),
        other => panic!("expected first text content block, got {other:?}"),
    }
}

#[cfg(feature = "live-chrome")]
fn indexed_element(elements: &[Value], tag: &str, text: &str) -> i64 {
    elements
        .iter()
        .find(|element| element["tag"] == tag && element["text"] == text)
        .and_then(|element| element["index"].as_i64())
        .unwrap_or_else(|| panic!("missing indexed {tag} element with text {text:?}"))
}

#[cfg(feature = "live-chrome")]
fn has_element(elements: &[Value], tag: &str, text: &str) -> bool {
    elements
        .iter()
        .any(|element| element["tag"] == tag && element["text"] == text)
}

#[cfg(feature = "live-chrome")]
fn data_url(html: &str) -> String {
    format!("data:text/html;base64,{}", BASE64_STANDARD.encode(html))
}

#[cfg(feature = "live-chrome")]
async fn input_index(server: &BrowserUseMcpServer) -> anyhow::Result<i64> {
    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("browser_get_state should return structured JSON");
    Ok(indexed_element(
        state["interactive_elements"]
            .as_array()
            .expect("elements should be an array"),
        "input",
        "old value",
    ))
}

pub(crate) struct EnvGuard {
    previous: Vec<(&'static str, Option<String>)>,
}

/// Serializes tests that mutate the LLM environment. The happy-path extraction
/// test pins BROWSER_USE_LLM_* to a mock server while the missing-credentials test blanks
/// them; without the lock the two race and either can fail spuriously. Tokio's
/// mutex because the guard is held across awaits.
pub(crate) static LLM_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl EnvGuard {
    pub(crate) fn set_many(values: &[(&'static str, &str)]) -> Self {
        let previous = values
            .iter()
            .map(|(key, value)| {
                let previous = std::env::var(key).ok();
                std::env::set_var(key, value);
                (*key, previous)
            })
            .collect();
        Self { previous }
    }

    /// Blanks variables so credential resolution sees them as unset (the
    /// resolver filters empty values); `Drop` restores the originals.
    #[cfg(feature = "live-chrome")]
    fn blank_many(keys: &[&'static str]) -> Self {
        Self::set_many(&keys.iter().map(|key| (*key, "")).collect::<Vec<_>>())
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, previous) in self.previous.drain(..) {
            if let Some(value) = previous {
                std::env::set_var(key, value);
            } else {
                std::env::remove_var(key);
            }
        }
    }
}

#[cfg(feature = "live-chrome")]
#[derive(Debug)]
struct RecordedRequest {
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

#[cfg(feature = "live-chrome")]
impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header_name, _)| header_name.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[cfg(feature = "live-chrome")]
struct MockHttpServer {
    address: std::net::SocketAddr,
    request: tokio::sync::oneshot::Receiver<RecordedRequest>,
}

#[cfg(feature = "live-chrome")]
impl MockHttpServer {
    async fn spawn_json(response_body: String) -> anyhow::Result<Self> {
        Self::spawn("application/json", response_body).await
    }

    async fn spawn_html(response_body: &str) -> anyhow::Result<Self> {
        Self::spawn("text/html; charset=utf-8", response_body.to_owned()).await
    }

    async fn spawn(content_type: &'static str, response_body: String) -> anyhow::Result<Self> {
        Self::spawn_raw(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response_body}",
            response_body.len()
        ))
        .await
    }

    async fn spawn_raw(response: String) -> anyhow::Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let (tx, request) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(recorded) = read_http_request(&mut stream).await else {
                return;
            };
            let _ = tokio::io::AsyncWriteExt::write_all(&mut stream, response.as_bytes()).await;
            let _ = tx.send(recorded);
        });

        Ok(Self { address, request })
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.address)
    }

    async fn received_request(self) -> anyhow::Result<RecordedRequest> {
        Ok(self.request.await?)
    }
}

#[cfg(feature = "live-chrome")]
async fn read_http_request(stream: &mut tokio::net::TcpStream) -> anyhow::Result<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut scratch = [0_u8; 1024];
    let header_end = loop {
        let read = tokio::io::AsyncReadExt::read(stream, &mut scratch).await?;
        if read == 0 {
            anyhow::bail!("connection closed before request headers");
        }
        buffer.extend_from_slice(&scratch[..read]);
        if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
    };

    let headers_text = std::str::from_utf8(&buffer[..header_end])?;
    let mut lines = headers_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| anyhow::anyhow!("missing request line"))?;
    let path = request_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("missing request path"))?
        .to_owned();
    let headers = lines
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_owned(), value.trim().to_owned()))
        })
        .collect::<Vec<_>>();
    let content_length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);

    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        let read = tokio::io::AsyncReadExt::read(stream, &mut scratch).await?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&scratch[..read]);
    }
    body.truncate(content_length);

    Ok(RecordedRequest {
        path,
        headers,
        body,
    })
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn top_document_overlay_does_not_occlude_an_iframe_button() -> anyhow::Result<()> {
    // Paint-order occlusion unions rects from every document together, but
    // DOMSnapshot bounds are frame-local. The opaque header below occupies
    // (0,0)-(400,120) in the TOP document; the iframe button's frame-local rect is
    // (20,20)-(120,50), which sits inside it numerically while being nowhere near
    // it on screen (the iframe starts 300px down). Unscoped, the button is culled.
    const PAGE: &str = "data:text/html,<title>Overlay</title><style>body{margin:0}</style><body><script>\
{\
var f=document.createElement('iframe');\
f.setAttribute('style','position:absolute;top:300px;left:50px;width:400px;height:200px;border:0');\
document.body.appendChild(f);\
var d=f.contentDocument;\
d.body.setAttribute('style','margin:0');\
var b=d.createElement('button');\
b.textContent='InnerBtn';\
b.setAttribute('style','position:absolute;top:20px;left:20px;width:100px;height:30px');\
b.onclick=function(){parent.document.title='INNER'};\
d.body.appendChild(b);\
var h=document.createElement('div');\
h.setAttribute('style','position:absolute;top:0;left:0;width:400px;height:120px;background:white;opacity:1');\
document.body.appendChild(h);\
}</script>";

    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call("browser_navigate", json!({"url": PAGE})))
        .await?;
    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("state");

    assert!(
        state["interactive_elements"]
            .as_array()
            .expect("elements array")
            .iter()
            .any(|element| element["text"].as_str() == Some("InnerBtn")),
        "an opaque top-document header must not occlude a button in a different document, got {}",
        state["interactive_elements"]
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn clicking_a_button_inside_an_offset_iframe_hits_that_button() -> anyhow::Result<()> {
    // Click dispatches a synthetic mouse event at the element's snapshot centre,
    // so this pins the coordinate space of iframe content. The layout is chosen so
    // a frame-LOCAL centre for InnerBtn (~70,35) lands squarely on TopBtn
    // (10..110 x 10..40): if bounds were frame-local the wrong button would fire,
    // and the title would read TOP instead of INNER.
    const PAGE: &str = "data:text/html,<title>IF</title><style>body{margin:0}</style><script>\
window.onload=function(){\
var t=document.createElement('button');\
t.textContent='TopBtn';\
t.setAttribute('style','position:absolute;top:10px;left:10px;width:100px;height:30px');\
t.onclick=function(){document.title='TOP'};\
document.body.appendChild(t);\
var f=document.createElement('iframe');\
f.setAttribute('style','position:absolute;top:300px;left:50px;width:400px;height:200px;border:0');\
document.body.appendChild(f);\
var d=f.contentDocument;\
d.body.setAttribute('style','margin:0');\
var b=d.createElement('button');\
b.textContent='InnerBtn';\
b.setAttribute('style','position:absolute;top:20px;left:20px;width:100px;height:30px');\
b.onclick=function(){parent.document.title='INNER'};\
d.body.appendChild(b);\
};</script>";

    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call("browser_navigate", json!({"url": PAGE})))
        .await?;

    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("state");
    let elements = state["interactive_elements"]
        .as_array()
        .expect("elements array");
    let inner = elements
        .iter()
        .find(|element| element["text"].as_str() == Some("InnerBtn"))
        .expect("the iframe button should be indexed");
    let inner_index = inner["index"].as_i64().expect("index");

    server
        .call_browser_tool(call("browser_click", json!({"index": inner_index})))
        .await?;

    let title = server.actor().evaluate("document.title").await?;
    assert_eq!(
        title,
        json!("INNER"),
        "clicking the iframe button must hit it, not the top-document button"
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn navigating_a_page_that_never_finishes_loading_still_succeeds() -> anyhow::Result<()> {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // Serves the document in full, then never answers the image request. The DOM
    // is complete and usable but the `load` event never fires -- the everyday case
    // of an analytics beacon or a hanging subresource. A readiness timeout must
    // therefore report a partial load, NOT fail the navigation and strand the
    // agent on a page it could have worked with.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let base = format!("http://{}", listener.local_addr().unwrap());
    // Detached: the server parks on incoming() with the hung connection held open,
    // so it is never joined -- it dies with the test process.
    std::thread::spawn(move || {
        let mut hung = Vec::new();
        for stream in listener.incoming() {
            let mut stream = match stream {
                Ok(stream) => stream,
                Err(_) => break,
            };
            let mut chunk = [0u8; 1024];
            let read = stream.read(&mut chunk).unwrap_or(0);
            if read == 0 {
                continue;
            }
            let request = String::from_utf8_lossy(&chunk[..read]).to_string();
            if request.contains("/hang") {
                // Hold the connection open, unanswered, so `load` never fires.
                hung.push(stream);
                continue;
            }
            let body = "<title>Partial</title><h1 id=h>ready</h1><img src=\"/hang\">";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            // Keep serving until the test drops the listener.
            if hung.len() > 4 {
                break;
            }
        }
    });

    let server_handle = BrowserUseMcpServer::new();
    let result = server_handle
        .call_browser_tool(call("browser_navigate", json!({"url": base})))
        .await?;
    assert_ne!(
        result.is_error,
        Some(true),
        "a page whose subresource hangs must not fail the navigation: {}",
        text_content(&result)
    );

    let html = server_handle
        .call_browser_tool(call("browser_get_html", json!({"selector": "#h"})))
        .await?;
    assert!(
        text_content(&html).contains("ready"),
        "the committed DOM must be usable, got {}",
        text_content(&html)
    );

    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn screenshot_saves_to_path_in_requested_format() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": "data:text/html,<title>Shot</title><h1 style='color:teal'>Saved</h1>"}),
        ))
        .await?;

    // Parent directory deliberately does not exist yet — the tool creates it.
    let dir = std::env::temp_dir().join(format!("bu-shot-{}", std::process::id()));
    let jpeg_path = dir.join("default.jpg");

    // Default format is JPEG.
    let result = server
        .call_browser_tool(call(
            "browser_screenshot",
            json!({"path": jpeg_path.to_str().unwrap()}),
        ))
        .await?;
    let metadata: serde_json::Value = serde_json::from_str(text_content(&result))?;
    let saved_to = metadata["saved_to"].as_str().expect("saved_to reported");
    let bytes = std::fs::read(saved_to)?;
    assert!(
        bytes.starts_with(b"\xff\xd8\xff"),
        "default save must be JPEG bytes"
    );
    assert_eq!(
        bytes.len() as u64,
        metadata["size_bytes"].as_u64().unwrap(),
        "file on disk must be the same bytes as reported"
    );
    assert!(matches!(
        result.content.get(1),
        Some(rmcp::model::ContentBlock::Image(image)) if image.mime_type == "image/jpeg"
    ));

    // PNG stays available as an explicit option.
    let png_path = dir.join("lossless.png");
    let result = server
        .call_browser_tool(call(
            "browser_screenshot",
            json!({"path": png_path.to_str().unwrap(), "format": "png"}),
        ))
        .await?;
    let metadata: serde_json::Value = serde_json::from_str(text_content(&result))?;
    let bytes = std::fs::read(metadata["saved_to"].as_str().unwrap())?;
    assert!(
        bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "format=png must save PNG bytes"
    );
    assert!(matches!(
        result.content.get(1),
        Some(rmcp::model::ContentBlock::Image(image)) if image.mime_type == "image/png"
    ));

    // A typo'd format is an explicit INVALID_PARAMS, not a silent default.
    let error = server
        .call_browser_tool(call("browser_screenshot", json!({"format": "webp"})))
        .await
        .expect_err("unknown format must be rejected");
    assert!(error.message.contains("jpeg"), "{}", error.message);

    // An unwritable path (under a regular file) is a tool error, not a panic.
    let blocked = server
        .call_browser_tool(call(
            "browser_screenshot",
            json!({"path": jpeg_path.join("under-a-file.jpg").to_str().unwrap()}),
        ))
        .await?;
    assert_eq!(blocked.is_error, Some(true));

    std::fs::remove_dir_all(&dir).ok();
    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn read_clipboard_captures_what_a_copy_button_copied() -> anyhow::Result<()> {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // The real use case: a site puts text on the clipboard behind a "Copy"
    // button (API keys, share links, generated output) and never renders it
    // anywhere scrapeable. Clicking the button and reading it back is the only
    // way to get it without a human pressing Cmd-V.
    //
    // Served over http://127.0.0.1 rather than a data: URL because the async
    // clipboard API only exists in a SECURE CONTEXT; on a data: URL
    // navigator.clipboard is undefined outright.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind page server");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut chunk = [0u8; 2048];
            if stream.read(&mut chunk).unwrap_or(0) == 0 {
                continue;
            }
            let body = "<title>Copy</title><body><button id=c>Copy</button><script>document.getElementById('c').onclick=function(){navigator.clipboard.writeText('sk-secret-value-123')}</script>";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        }
    });

    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call(
            "browser_navigate",
            json!({"url": format!("http://127.0.0.1:{port}/")}),
        ))
        .await?;
    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?
        .structured_content
        .expect("state");
    let index = state["interactive_elements"]
        .as_array()
        .expect("elements")
        .iter()
        .find(|element| element["text"].as_str() == Some("Copy"))
        .and_then(|element| element["index"].as_i64())
        .expect("the copy button should be indexed");

    server
        .call_browser_tool(call("browser_click", json!({"index": index})))
        .await?;

    let target = std::env::temp_dir().join(format!("bu-clip-{}/copied.txt", std::process::id()));
    let result = server
        .call_browser_tool(call(
            "browser_read_clipboard",
            json!({"path": target.to_str().unwrap()}),
        ))
        .await?;
    assert_ne!(
        result.is_error,
        Some(true),
        "clipboard read failed: {}",
        text_content(&result)
    );

    let metadata: serde_json::Value = serde_json::from_str(text_content(&result))?;
    let saved_to = metadata["saved_to"].as_str().expect("saved_to reported");
    assert_eq!(std::fs::read_to_string(saved_to)?, "sk-secret-value-123");
    assert_eq!(metadata["chars"].as_u64(), Some(19));

    std::fs::remove_dir_all(target.parent().unwrap()).ok();
    Ok(())
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn delayed_coordinate_copy_is_visible_to_clipboard_reader() -> anyhow::Result<()> {
    let page = MockHttpServer::spawn_html(
        r#"<title>Delayed Menu</title><body>
        <button id=open style='position:absolute;left:40px;top:50px;width:80px;height:40px'>Open</button>
        <script>
            document.getElementById('open').onclick = () => setTimeout(() => {
                const copy = document.createElement('button');
                copy.textContent = 'Copy';
                copy.style = 'position:absolute;left:40px;top:110px;width:80px;height:40px';
                copy.onclick = () => {
                    document.body.dataset.copyClicked = 'yes';
                    navigator.clipboard.writeText('new-value');
                };
                document.body.append(copy);
            }, 300);
        </script>"#,
    )
    .await?;

    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call("browser_navigate", json!({"url": page.base_url()})))
        .await?;

    server
        .call_browser_tool(call(
            "browser_click",
            json!({"coordinate_x": 80, "coordinate_y": 70}),
        ))
        .await?;
    server
        .call_browser_tool(call(
            "browser_click",
            json!({"coordinate_x": 80, "coordinate_y": 130}),
        ))
        .await?;
    let clicked = server
        .actor()
        .evaluate("document.body.dataset.copyClicked")
        .await?;
    let copied = server.actor().read_clipboard().await?;
    assert_eq!(
        clicked,
        json!("yes"),
        "the second click must wait for the delayed menu item"
    );
    assert_eq!(
        copied, "new-value",
        "a delayed write triggered by the click must replace the old clipboard value"
    );

    Ok(())
}

/// Runs without the `live-chrome` feature: these paths reject or format before the
/// actor is touched, so no browser is launched.
mod without_chrome {
    use super::super::{browser_tool_error, masked_typed_text, typed_message, BrowserUseMcpServer};
    use rmcp::model::{CallToolRequestParams, ErrorCode};
    use serde_json::{json, Map, Value};

    // A stray single coordinate used to fall through to "requires an index".
    #[tokio::test]
    async fn typing_rejects_a_single_coordinate_and_names_the_pair() {
        let server = BrowserUseMcpServer::new();
        for stray in [json!({"coordinate_x": 150}), json!({"coordinate_y": 30})] {
            let Value::Object(mut arguments) = stray else {
                unreachable!("object literal")
            };
            arguments.insert("text".into(), json!("x"));
            let error = server
                .call_browser_tool(
                    CallToolRequestParams::new("browser_type")
                        .with_arguments(Map::from_iter(arguments)),
                )
                .await
                .expect_err("one coordinate alone is not a target");
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
            assert!(
                error.message.contains("both coordinate_x and coordinate_y"),
                "the error must name the missing half: {}",
                error.message
            );
        }
    }

    #[test]
    fn a_tool_error_carries_its_cause() {
        let error = anyhow::anyhow!("net::ERR_CONNECTION_REFUSED").context("failed to navigate");
        let result = browser_tool_error("browser_navigate failed", error);
        assert_eq!(result.is_error, Some(true));
        assert!(matches!(
            result.content.first(),
            Some(rmcp::model::ContentBlock::Text(text)) if text.text
                == "browser_navigate failed: failed to navigate: net::ERR_CONNECTION_REFUSED"
        ));
        // As chromiumoxide's errors do, which name themselves as their cause.
        let error = anyhow::anyhow!("gone").context("gone").context("failed");
        let result = browser_tool_error("browser_click failed", error);
        assert!(matches!(
            result.content.first(),
            Some(rmcp::model::ContentBlock::Text(text)) if text.text
                == "browser_click failed: failed: gone"
        ));
    }

    #[tokio::test]
    async fn uploads_need_paths_and_one_target() {
        let server = BrowserUseMcpServer::new();
        for (arguments, named) in [
            (json!({"index": 1}), "paths"),
            (json!({"index": 1, "paths": []}), "paths"),
            (json!({"index": 1, "paths": "a.txt"}), "paths"),
            (json!({"index": 1, "paths": ["a.txt", 2]}), "paths"),
            (json!({"paths": ["a.txt"]}), "index or selector"),
            (
                json!({"index": null, "selector": null, "paths": ["a.txt"]}),
                "index or selector",
            ),
            (
                json!({"index": 1, "selector": "input", "paths": ["a.txt"]}),
                "index or selector",
            ),
            (json!({"index": -1, "paths": ["a.txt"]}), "index"),
        ] {
            let Value::Object(object) = arguments.clone() else {
                unreachable!("object literal")
            };
            let error = server
                .call_browser_tool(
                    CallToolRequestParams::new("browser_upload_file").with_arguments(object),
                )
                .await
                .expect_err("invalid arguments");
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{arguments}");
            assert!(error.message.contains(named), "{}", error.message);
        }
    }

    #[test]
    fn a_read_back_never_shows_what_the_echo_hides() {
        for (text, sensitive, shown, want) in [
            ("Zurich", false, None, "Typed 'Zurich' into element 2"),
            (
                "Zurich",
                false,
                Some("Zur"),
                "Typed 'Zurich' into element 2 (field now shows \"Zur\")",
            ),
            (
                "person@example.com",
                false,
                Some("person@"),
                "Typed <email> into element 2 (field now shows <7 characters, hidden>)",
            ),
            (
                "hunter2",
                true,
                Some("hunt"),
                "Typed <7 characters, hidden> into element 2 (field now shows <4 characters, hidden>)",
            ),
        ] {
            assert_eq!(typed_message(2, text, sensitive, shown), want);
        }
        let long = typed_message(0, "x", false, Some(&"é".repeat(61)));
        assert!(
            long.ends_with(&format!("\"{}…\")", "é".repeat(60))),
            "{long}"
        );
    }

    #[test]
    fn typed_text_is_masked_in_the_tool_echo_by_shape() {
        for (text, want) in [
            ("person@example.com", "<email>"),
            ("a1b2c3d4e5f6-g7h8", "<credential>"),
            ("Alex", "'Alex'"),
            ("a@b", "'a@b'"),
            ("hello world, 2026!", "'hello world, 2026!'"),
            ("", "''"),
        ] {
            assert_eq!(masked_typed_text(text), want, "text {text:?}");
        }
    }
}
