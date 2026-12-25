//! Pages nested deeper than the DevTools protocol can nest an answer.

use super::{call, data_url, text_content, BrowserUseMcpServer, EnvGuard, MockHttpServer};
use super::{indexed_element, LLM_ENV_LOCK};
use serde_json::{json, Value};

/// Controls below `depth` elements: plain ones, one in a shadow root and one as deep in a frame.
fn page(depth: usize) -> String {
    let nested = |inner: &str| "<div>".repeat(depth) + inner + &"</div>".repeat(depth);
    let framed = nested("<button onclick=parent.hit(`frame`)>Framed</button>");
    let bottom = nested(&format!(
        "<p>At the bottom</p><button onclick=hit('button')>Deep</button><input id=field placeholder=Field>\
         <x-host><template shadowrootmode=open><button onclick=hit('shadow')>Shadow</button></template></x-host>\
         <iframe srcdoc='{framed}'></iframe>"
    ));
    format!("<!doctype html><title>Hits:</title><script>hit = what => document.title += ' ' + what</script>{bottom}")
}

async fn tool(
    server: &BrowserUseMcpServer,
    name: &'static str,
    arguments: Value,
) -> anyhow::Result<rmcp::model::CallToolResult> {
    let result = server.call_browser_tool(call(name, arguments)).await?;
    assert_ne!(result.is_error, Some(true), "{name}: {result:?}");
    Ok(result)
}

#[tokio::test]
async fn the_controls_of_a_deeply_nested_page_can_be_used() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    for depth in [60, 150, 500] {
        let url = data_url(&page(depth));
        tool(&server, "browser_navigate", json!({ "url": url })).await?;
        let state = tool(&server, "browser_get_state", json!({})).await?;
        let state = state.structured_content.expect("structured state");
        let elements = state["interactive_elements"].as_array().expect("elements");

        for button in ["Deep", "Shadow", "Framed"] {
            let index = indexed_element(elements, "button", button);
            tool(&server, "browser_click", json!({ "index": index })).await?;
        }
        let field = indexed_element(elements, "input", "Field");
        let typed = json!({ "index": field, "text": "typed" });
        tool(&server, "browser_type", typed).await?;
        let shown = "[document.title, field.value]";
        let shown = server.actor().evaluate(shown).await?;
        let want = json!(["Hits: button shadow frame", "typed"]);
        assert_eq!(shown, want, "{depth} deep");

        for selector in [json!({}), json!({ "selector": "body" })] {
            let html = tool(&server, "browser_get_html", selector).await?;
            let html = text_content(&html);
            assert!(html.contains("<p>At the bottom</p>"), "{depth} deep");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_deeply_nested_page_can_be_extracted() -> anyhow::Result<()> {
    let _env_lock = LLM_ENV_LOCK.lock().await;
    let answer = json!({"choices": [{"message": {"content": "read it"}, "finish_reason": "stop"}]});
    let llm_server = MockHttpServer::spawn_json(answer.to_string()).await?;
    let _env = EnvGuard::set_many(&[
        ("BROWSER_USE_LLM_API_KEY", "test-key"),
        ("BROWSER_USE_LLM_BASE_URL", &llm_server.base_url()),
        ("BROWSER_USE_LLM_MODEL", "test-model"),
        ("BROWSER_USE_LLM_API", "openai-chat"),
        (
            "BROWSER_USE_ENV_FILE",
            "/nonexistent/browser-use-test-isolation.env",
        ),
    ]);
    let server = BrowserUseMcpServer::new();
    let url = data_url(&page(500));
    tool(&server, "browser_navigate", json!({ "url": url })).await?;
    let query = json!({ "query": "What is at the bottom?" });
    let extracted = tool(&server, "browser_extract_content", query).await?;
    assert!(
        text_content(&extracted).contains("read it"),
        "{extracted:?}"
    );
    let asked = llm_server.received_request().await?.body;
    assert!(String::from_utf8(asked)?.contains("At the bottom"));
    Ok(())
}
