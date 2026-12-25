//! browser_extract_content and its error text.
use super::*;

#[test]
fn a_tool_error_names_the_cause_under_its_context() {
    let error = anyhow::anyhow!("Connection refused").context("could not reach the browser");
    let result = crate::browser_tool_error("browser_click failed", error);
    assert_eq!(
        text_content(&result),
        "browser_click failed: could not reach the browser: Connection refused"
    );
}

#[cfg(feature = "live-chrome")]
async fn extract_from_a_blank_page() -> anyhow::Result<rmcp::model::CallToolResult> {
    let server = BrowserUseMcpServer::new();
    let page = json!({"url": "data:text/html,<title>Extract</title><h1>x</h1>"});
    server
        .call_browser_tool(call("browser_navigate", page))
        .await?;
    let query = json!({"query": "anything"});
    Ok(server
        .call_browser_tool(call("browser_extract_content", query))
        .await?)
}

#[tokio::test]
#[cfg(feature = "live-chrome")]
async fn an_extraction_reports_a_rate_limit_it_cannot_wait_out_in_time() -> anyhow::Result<()> {
    let _env_lock = LLM_ENV_LOCK.lock().await;
    let body = r#"{"error":{"message":"slow down"}}"#;
    let llm_server = MockHttpServer::spawn_raw(format!(
        "HTTP/1.1 429 Too Many Requests\r\nretry-after: 55\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    ))
    .await?;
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
    let started = std::time::Instant::now();
    let result = extract_from_a_blank_page().await?;
    assert!(result.is_error.unwrap_or(false), "{result:?}");
    assert!(text_content(&result).contains("slow down"), "{result:?}");
    assert!(started.elapsed().as_secs() < 40, "{:?}", started.elapsed());
    Ok(())
}

#[tokio::test]
#[cfg(all(feature = "live-chrome", feature = "bedrock"))]
async fn extraction_uses_the_same_provider_selection_as_the_agent() -> anyhow::Result<()> {
    let _env_lock = LLM_ENV_LOCK.lock().await;
    let llm_server = MockHttpServer::spawn_json(
        json!({
            "output": {"message": {"role": "assistant", "content": [{"text": "from bedrock"}]}},
            "stopReason": "end_turn",
            "usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2},
            "metrics": {"latencyMs": 1}
        })
        .to_string(),
    )
    .await?;
    let _env = EnvGuard::set_many(&[
        ("BROWSER_USE_LLM_API", "bedrock"),
        ("BROWSER_USE_LLM_MODEL", "fixture"),
        (
            "BROWSER_USE_ENV_FILE",
            "/nonexistent/browser-use-test-isolation.env",
        ),
        ("AWS_ENDPOINT_URL", &llm_server.base_url()),
        ("AWS_ACCESS_KEY_ID", "fixture"),
        ("AWS_SECRET_ACCESS_KEY", "fixture"),
        ("AWS_REGION", "us-east-1"),
    ]);
    let result = extract_from_a_blank_page().await?;
    assert!(text_content(&result).contains("from bedrock"), "{result:?}");
    Ok(())
}
