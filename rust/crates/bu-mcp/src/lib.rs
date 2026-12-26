//! Minimal MCP server for the Rust browser-use rewrite.

use std::{
    future::{self, Future},
    io::Cursor,
    sync::Arc,
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use bu_actor::{ActorHandle, ClickOutcome, ScreenshotFormat, TypeOutcome};
use bu_dom::extract_clean_markdown;
use bu_llm::{message, CompletionRequest};
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerInfo, Tool,
    },
    service::{RequestContext, RoleServer},
    transport::io::stdio,
    ErrorData, ServerHandler, ServiceExt,
};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, BufReader};

const SESSION_ID: &str = "default";
const NOTICE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

mod agent;
mod exec;
mod handshake;
mod tools;
mod upload;
use agent::Progress;
use exec::Exec;
pub use tools::low_level_tools;

/// Minimal rmcp server implementation for the browser-use MCP surface.
#[derive(Debug, Clone)]
pub struct BrowserUseMcpServer {
    actor: ActorHandle,
    // Serializes autonomous agent runs so they can't drive the single shared
    // browser concurrently or interleave their scoped allowed_domains policy
    // save/restore (which would corrupt the base policy).
    agent_lock: Arc<tokio::sync::Mutex<()>>,
    exec: Exec,
}

impl Default for BrowserUseMcpServer {
    fn default() -> Self {
        Self::with_actor(ActorHandle::spawn())
    }
}

impl BrowserUseMcpServer {
    /// Creates a new browser-use MCP server.
    pub fn new() -> Self {
        Self::default()
    }

    fn with_actor(actor: ActorHandle) -> Self {
        Self {
            exec: Exec::new(actor.clone()),
            actor,
            agent_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// Creates a server whose actor reports Chromium launches to `launch_counter`.
    #[cfg(feature = "live-chrome")]
    pub fn with_browser_launch_counter(
        launch_counter: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        Self::with_actor(ActorHandle::spawn_with_launch_counter(launch_counter))
    }

    /// Returns the underlying actor handle for live browser integration tests.
    #[cfg(feature = "live-chrome")]
    pub fn actor(&self) -> ActorHandle {
        self.actor.clone()
    }

    #[cfg(test)]
    async fn call_browser_tool(
        &self,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult, ErrorData> {
        self.call_until(request, None, future::pending()).await
    }

    /// Runs one tool. `cancelled` ends the two that can run for minutes; the others finish.
    async fn call_until(
        &self,
        request: CallToolRequestParams,
        progress: Option<Progress>,
        cancelled: impl Future<Output = ()> + Send,
    ) -> Result<CallToolResult, ErrorData> {
        if !low_level_tools()
            .iter()
            .any(|tool| tool.name == request.name)
        {
            return Err(ErrorData::new(
                ErrorCode::METHOD_NOT_FOUND,
                format!("Unknown tool: {}", request.name),
                None,
            ));
        }

        let _driving = match request.name.as_ref() {
            exec::TOOL => None,
            // Its cells hold the dialogs themselves.
            agent::TOOL => {
                self.actor.hold_dialogs(false);
                None
            }
            _ => Some(self.actor.drive()),
        };
        let mut result = self.dispatch(request, progress, cancelled).await?;
        // Nobody reads this one: what happened stays for the next reply.
        if result == cancelled_result() {
            return Ok(result);
        }
        // browser_get_state carries these in its JSON. A cell that runs on can keep the actor
        // busy, and its reply must not wait for that.
        let notices = tokio::time::timeout(NOTICE_WAIT, self.actor.take_notices());
        let notices = notices.await.map(Result::unwrap_or_default);
        let notices = notices.unwrap_or_default();
        if !notices.is_empty() {
            result.content.push(ContentBlock::text(notices.join("\n")));
        }
        Ok(result)
    }

    async fn dispatch(
        &self,
        request: CallToolRequestParams,
        progress: Option<Progress>,
        cancelled: impl Future<Output = ()> + Send,
    ) -> Result<CallToolResult, ErrorData> {
        match request.name.as_ref() {
            "browser_navigate" => self.navigate(request.arguments).await,
            "browser_get_state" => self.get_state(request.arguments).await,
            "browser_click" => self.click(request.arguments).await,
            "browser_type" => self.type_text(request.arguments).await,
            "browser_paste_at_coordinates" => self.paste_at_coordinates(request.arguments).await,
            "browser_press_key" => self.press_key(request.arguments).await,
            "browser_select_option" => self.select_option(request.arguments).await,
            "browser_upload_file" => self.upload_file(request.arguments).await,
            "browser_get_html" => self.get_html(request.arguments).await,
            "browser_extract_content" => self.extract_content(request.arguments).await,
            "browser_screenshot" => self.screenshot(request.arguments).await,
            "browser_set_viewport" => self.set_viewport(request.arguments).await,
            "browser_read_clipboard" => self.read_clipboard(request.arguments).await,
            "browser_scroll" => self.scroll(request.arguments).await,
            "browser_go_back" => self.go_back().await,
            "browser_list_tabs" => self.list_tabs().await,
            "browser_switch_tab" => self.switch_tab(request.arguments).await,
            "browser_close_tab" => self.close_tab(request.arguments).await,
            agent::TOOL => {
                self.retry_agent(request.arguments, progress, cancelled)
                    .await
            }
            exec::TOOL => tokio::select! {
                result = self.exec.call(request.arguments.as_ref()) => Ok(result),
                () = cancelled => Ok(cancelled_result()),
            },
            "browser_list_sessions" => self.list_sessions().await,
            "browser_close_session" => self.close_session(request.arguments).await,
            "browser_close_all" => self.close_all().await,
            name => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "{name} is not implemented yet"
            ))])),
        }
    }

    async fn navigate(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let url = arguments
            .as_ref()
            .and_then(|args| args.get("url"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ErrorData::new(
                    ErrorCode::INVALID_PARAMS,
                    "browser_navigate requires a string url argument",
                    None,
                )
            })?;
        let new_tab = optional_bool(arguments.as_ref(), "new_tab").unwrap_or(false);

        let loading_status = match self.actor.navigate(url.to_owned(), new_tab).await {
            Ok(status) => status,
            Err(error) => return Ok(browser_tool_error("browser_navigate failed", error)),
        };

        let mut message = if new_tab {
            format!("Opened new tab with URL: {url}")
        } else {
            format!("Navigated to: {url}")
        };
        // Report a partial load rather than hiding it: the navigation succeeded
        // and the DOM is actionable, but the model should know the page may still
        // be filling in before it concludes something is missing.
        if let Some(status) = loading_status {
            message.push_str(&format!(" (note: {status})"));
        }
        Ok(CallToolResult::success(vec![ContentBlock::text(message)]))
    }

    async fn get_state(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let include_screenshot =
            optional_bool(arguments.as_ref(), "include_screenshot").unwrap_or(false);
        // Recoverable browser failures return a tool error (isError), not a
        // JSON-RPC protocol error, so the model can read and react to them.
        let snapshot = match self.actor.get_state(include_screenshot).await {
            Ok(snapshot) => snapshot,
            Err(error) => return Ok(browser_tool_error("browser_get_state failed", error)),
        };
        let interactive_elements = snapshot
            .elements
            .into_iter()
            .map(|element| {
                let mut entry = json!({
                    "index": element.index,
                    "tag": element.tag,
                    "text": element.text,
                    "href": element.href,
                    "value": element.value,
                    "checked": element.checked
                });
                if !element.states.is_empty() {
                    entry["states"] = json!(element.states);
                }
                if element.hidden {
                    entry["hidden"] = json!(true);
                }
                entry
            })
            .collect::<Vec<_>>();
        let tabs = snapshot
            .tabs
            .into_iter()
            .map(|tab| {
                json!({
                    "id": tab.id,
                    "tab_id": tab.id,
                    "target_id": tab.target_id,
                    "url": tab.url,
                    "title": tab.title,
                    "active": tab.active
                })
            })
            .collect::<Vec<_>>();

        let mut payload = json!({
            "url": snapshot.page.url,
            "title": snapshot.page.title,
            "interactive_elements": interactive_elements,
            "tabs": tabs
        });
        if let Some(error) = snapshot.page.load_error {
            payload["load_error"] = json!(format!("the page did not load: {error}"));
        }
        if !snapshot.notices.is_empty() {
            payload["notices"] = json!(snapshot.notices);
        }

        // Return the screenshot as an image content block (like Python), not
        // base64 nested in the JSON.
        let mut result = CallToolResult::structured(payload);
        if let Some(screenshot) = snapshot.screenshot {
            result.content.push(ContentBlock::image(
                BASE64_STANDARD.encode(screenshot),
                "image/jpeg",
            ));
        }
        Ok(result)
    }

    async fn click(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let coordinate_x = optional_i64(arguments.as_ref(), "coordinate_x");
        let coordinate_y = optional_i64(arguments.as_ref(), "coordinate_y");
        if let (Some(x), Some(y)) = (coordinate_x, coordinate_y) {
            if let Err(error) = self.actor.click_coordinates(x as f64, y as f64).await {
                return Ok(browser_tool_error("browser_click failed", error));
            }

            return Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "Clicked at coordinates ({x}, {y})"
            ))]));
        }
        let has_index = given(arguments.as_ref(), "index").is_some();
        // A single stray coordinate is an error only when no index is given;
        // otherwise fall through to index-based click (matching Python).
        if (coordinate_x.is_some() || coordinate_y.is_some()) && !has_index {
            return Err(ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                "browser_click requires both coordinate_x and coordinate_y when using coordinate mode",
                None,
            ));
        }

        let index = required_usize(arguments.as_ref(), "index", "browser_click")?;
        let new_tab = optional_bool(arguments.as_ref(), "new_tab").unwrap_or(false);
        let outcome = match self.actor.click(index, new_tab).await {
            Ok(outcome) => outcome,
            Err(error) => return Ok(browser_tool_error("browser_click failed", error)),
        };

        let message = match outcome {
            ClickOutcome::Clicked => format!("Clicked element {index}"),
            ClickOutcome::OpenedNewTab(url) => {
                format!(
                    "Clicked element {index} and opened in new tab {}...",
                    prefix_chars(&url, 20)
                )
            }
            ClickOutcome::NewTabUnsupported => {
                format!("Clicked element {index} (new tab not supported for non-link elements)")
            }
            ClickOutcome::TakenBy(taker) => {
                format!(
                    "Clicked element {index}, but {taker} took the click there. If the page did not \
                     react, close what is in the way (browser_screenshot shows it) and click again"
                )
            }
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(message)]))
    }

    async fn type_text(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let text = required_str(arguments.as_ref(), "text", "browser_type")?.to_owned();
        let coordinate_x = optional_i64(arguments.as_ref(), "coordinate_x");
        let coordinate_y = optional_i64(arguments.as_ref(), "coordinate_y");
        let has_index = given(arguments.as_ref(), "index").is_some();
        // Unlike `browser_click`, `browser_type` has no Python precedent for
        // preferring one mode silently, so mixing them is an error rather than a
        // guess about which target the caller meant.
        if has_index && (coordinate_x.is_some() || coordinate_y.is_some()) {
            return Err(ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                "browser_type takes either index or coordinate_x+coordinate_y, not both",
                None,
            ));
        }
        if let (Some(x), Some(y)) = (coordinate_x, coordinate_y) {
            let clear = optional_bool(arguments.as_ref(), "clear").unwrap_or(true);
            let sensitive = match self
                .actor
                .type_at_coordinates(x as f64, y as f64, text.clone(), clear)
                .await
            {
                Ok(sensitive) => sensitive,
                Err(error) => return Ok(browser_tool_error("browser_type failed", error)),
            };
            return Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "Typed {} at coordinates ({x}, {y})",
                typed_text(&text, sensitive)
            ))]));
        }

        if coordinate_x.is_some() || coordinate_y.is_some() {
            return Err(ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                "browser_type requires both coordinate_x and coordinate_y when using coordinate mode",
                None,
            ));
        }

        let index = required_usize(arguments.as_ref(), "index", "browser_type")?;
        let message = match self.actor.type_text(index, text.clone()).await {
            Ok(TypeOutcome::Selected(label)) => {
                format!("Selected '{label}' in element {index}")
            }
            Ok(TypeOutcome::Typed { sensitive, shown }) => {
                typed_message(index, &text, sensitive, shown.as_deref())
            }
            Err(error) => return Ok(browser_tool_error("browser_type failed", error)),
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(message)]))
    }

    async fn paste_at_coordinates(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let x = optional_i64(arguments.as_ref(), "coordinate_x").ok_or_else(|| {
            ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                "browser_paste_at_coordinates requires coordinate_x",
                None,
            )
        })?;
        let y = optional_i64(arguments.as_ref(), "coordinate_y").ok_or_else(|| {
            ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                "browser_paste_at_coordinates requires coordinate_y",
                None,
            )
        })?;
        let text =
            required_str(arguments.as_ref(), "text", "browser_paste_at_coordinates")?.to_owned();
        let clear = optional_bool(arguments.as_ref(), "clear").unwrap_or(true);
        let sensitive = match self
            .actor
            .paste_at_coordinates(x as f64, y as f64, text.clone(), clear)
            .await
        {
            Ok(sensitive) => sensitive,
            Err(error) => {
                return Ok(browser_tool_error(
                    "browser_paste_at_coordinates failed",
                    error,
                ))
            }
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Pasted {} at coordinates ({x}, {y})",
            typed_text(&text, sensitive)
        ))]))
    }

    async fn press_key(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let key = required_str(arguments.as_ref(), "key", "browser_press_key")?.to_owned();
        if let Err(error) = self.actor.press_key(key.clone()).await {
            return Ok(browser_tool_error("browser_press_key failed", error));
        }

        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Pressed {key}"
        ))]))
    }

    async fn select_option(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let index = required_usize(arguments.as_ref(), "index", "browser_select_option")?;
        let value = optional_str(arguments.as_ref(), "value").map(str::to_owned);
        let label = optional_str(arguments.as_ref(), "label").map(str::to_owned);
        let option_index = optional_i64(arguments.as_ref(), "option_index").map(|i| i as usize);
        // Exactly one selector is required; if none are provided the actor's JS
        // can't resolve a target option and returns a clear "no matching option"
        // error, but validating here gives a precise INVALID_PARAMS message.
        let provided = [value.is_some(), label.is_some(), option_index.is_some()]
            .iter()
            .filter(|&&flag| flag)
            .count();
        if provided == 0 {
            return Err(ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                "browser_select_option requires exactly one of value, label, or option_index",
                None,
            ));
        }

        let outcome = match self
            .actor
            .select_option(index, value, label, option_index)
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => return Ok(browser_tool_error("browser_select_option failed", error)),
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Selected '{}' (value '{}') in element {index}",
            outcome.label, outcome.value
        ))]))
    }

    async fn get_html(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let selector = optional_str(arguments.as_ref(), "selector");
        let html = match self.actor.get_html(selector.map(str::to_owned)).await {
            Ok(html) => html,
            Err(error) => return Ok(browser_tool_error("browser_get_html failed", error)),
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(html)]))
    }

    async fn extract_content(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let deadline = Instant::now() + EXTRACT_ANSWERS_WITHIN;
        let query = required_str(arguments.as_ref(), "query", "browser_extract_content")?;
        let extract_links = optional_bool(arguments.as_ref(), "extract_links").unwrap_or(false);

        // Recoverable browser failures return a tool error (isError), not a
        // JSON-RPC protocol error, so the model can read and react to them.
        let html = match self.actor.get_html(None).await {
            Ok(html) => html,
            Err(error) => return Ok(browser_tool_error("browser_extract_content failed", error)),
        };
        let page = match self.actor.page_state().await {
            Ok(page) => page,
            Err(error) => return Ok(browser_tool_error("browser_extract_content failed", error)),
        };
        let (markdown, _) = extract_clean_markdown(&html, extract_links);
        // Cap very large pages so a single extraction request stays bounded.
        let markdown = cap_markdown(&markdown, EXTRACT_MARKDOWN_CHAR_LIMIT);

        let system_prompt = "You extract information from clean webpage markdown. Answer the query directly and concisely using only the webpage content.";
        let user_prompt = format!(
            "<query>\n{query}\n</query>\n\n<webpage_content>\n{markdown}\n</webpage_content>"
        );
        // Missing/invalid LLM credentials are likewise a tool error: a protocol
        // error hides the actionable message ("no LLM credentials: set …") from
        // the caller, who then can only see that the tool failed.
        let llm = match build_agent_llm(None).await {
            Ok(llm) => llm,
            Err(error) => return Ok(browser_tool_error("browser_extract_content failed", error)),
        };
        let request = CompletionRequest {
            deadline: Some(deadline),
            ..vec![
                message("system", system_prompt),
                message("user", user_prompt),
            ]
            .into()
        };
        let answer = match llm.complete(request).await {
            Ok(completion) => completion.text,
            Err(error) => return Ok(browser_tool_error("browser_extract_content failed", error)),
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "<url>{}</url>\n<query>{query}</query>\n<result>{}</result>",
            page.url,
            answer.trim()
        ))]))
    }

    async fn screenshot(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        // `full` is upstream's name for it.
        let full_page = ["full_page", "full"]
            .into_iter()
            .any(|name| optional_bool(arguments.as_ref(), name) == Some(true));
        let max_dim = match arguments.as_ref().and_then(|args| args.get("max_dim")) {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_u64().and_then(|value| u32::try_from(value).ok()) {
                Some(max_dim) if max_dim > 0 => Some(max_dim),
                _ => {
                    return Err(ErrorData::new(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "browser_screenshot max_dim must be a positive integer, got {value}"
                        ),
                        None,
                    ))
                }
            },
        };
        let format = match optional_str(arguments.as_ref(), "format") {
            None => ScreenshotFormat::default(),
            Some(raw) => match ScreenshotFormat::parse(raw) {
                Some(format) => format,
                None => {
                    return Err(ErrorData::new(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "browser_screenshot format must be \"jpeg\" or \"png\", got {raw:?}"
                        ),
                        None,
                    ))
                }
            },
        };
        let image = match self.actor.screenshot(full_page, format, max_dim).await {
            Ok(image) => image,
            Err(error) => return Ok(browser_tool_error("browser_screenshot failed", error)),
        };
        // Optionally persist the capture. The tool result carries the image for
        // the caller to look at, but that is ephemeral — a saved file is what can
        // be attached to a test log or uploaded later.
        let mut saved: Option<String> = None;
        if let Some(path) = optional_str(arguments.as_ref(), "path") {
            match write_screenshot(path, &image) {
                Ok(saved_to) => saved = Some(saved_to),
                Err(error) => {
                    return Ok(browser_tool_error(
                        "browser_screenshot could not write path",
                        error,
                    ))
                }
            }
        }
        let metadata = match &saved {
            Some(path) => json!({ "size_bytes": image.len(), "saved_to": path }).to_string(),
            None => json!({ "size_bytes": image.len() }).to_string(),
        };

        Ok(CallToolResult::success(vec![
            ContentBlock::text(metadata),
            ContentBlock::image(BASE64_STANDARD.encode(image), format.mime()),
        ]))
    }

    async fn read_clipboard(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let text = match self.actor.read_clipboard().await {
            Ok(text) => text,
            Err(error) => return Ok(browser_tool_error("browser_read_clipboard failed", error)),
        };

        let mut saved: Option<String> = None;
        if let Some(path) = optional_str(arguments.as_ref(), "path") {
            match write_screenshot(path, text.as_bytes()) {
                Ok(saved_to) => saved = Some(saved_to),
                Err(error) => {
                    return Ok(browser_tool_error(
                        "browser_read_clipboard could not write path",
                        error,
                    ))
                }
            }
        }

        let metadata = match &saved {
            Some(path) => json!({ "chars": text.chars().count(), "saved_to": path }).to_string(),
            None => json!({ "chars": text.chars().count() }).to_string(),
        };
        Ok(CallToolResult::success(vec![
            ContentBlock::text(metadata),
            ContentBlock::text(text),
        ]))
    }

    async fn set_viewport(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let width = optional_i64(arguments.as_ref(), "width").ok_or_else(|| {
            ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                "browser_set_viewport requires width",
                None,
            )
        })?;
        let height = optional_i64(arguments.as_ref(), "height").ok_or_else(|| {
            ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                "browser_set_viewport requires height",
                None,
            )
        })?;
        let mobile = optional_bool(arguments.as_ref(), "mobile").unwrap_or(false);
        if width < 0 || height < 0 {
            return Err(ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                "browser_set_viewport width/height must not be negative",
                None,
            ));
        }

        let set = self
            .actor
            .set_viewport(width as u32, height as u32, mobile)
            .await;
        let (now_wide, now_high) = match set {
            Ok(size) => size,
            Err(error) => return Ok(browser_tool_error("browser_set_viewport failed", error)),
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(
            if width == 0 && height == 0 {
                format!("Viewport override cleared; the window is {now_wide}x{now_high}")
            } else {
                format!(
                    "Viewport set to {now_wide}x{now_high}{}",
                    if mobile { " (mobile)" } else { "" }
                )
            },
        )]))
    }

    async fn scroll(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let direction = optional_str(arguments.as_ref(), "direction").unwrap_or("down");
        if !matches!(direction, "up" | "down") {
            return Err(ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                "browser_scroll direction must be 'up' or 'down'",
                None,
            ));
        }

        if let Err(error) = self.actor.scroll(direction.to_owned()).await {
            return Ok(browser_tool_error("browser_scroll failed", error));
        }

        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Scrolled {direction}"
        ))]))
    }

    async fn go_back(&self) -> Result<CallToolResult, ErrorData> {
        let message = match self.actor.go_back().await {
            Ok(None) => "Navigated back".to_owned(),
            Ok(Some(status)) => format!("Navigated back (note: {status})"),
            Err(error) => return Ok(browser_tool_error("browser_go_back failed", error)),
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(message)]))
    }

    async fn list_tabs(&self) -> Result<CallToolResult, ErrorData> {
        let tabs = match self.actor.list_tabs().await {
            Ok(tabs) => tabs,
            Err(error) => return Ok(browser_tool_error("failed to list browser tabs", error)),
        }
        .into_iter()
        .map(|tab| {
            json!({
                "id": tab.id,
                "tab_id": tab.id,
                "target_id": tab.target_id,
                "url": tab.url,
                "title": tab.title,
                "active": tab.active
            })
        })
        .collect::<Vec<_>>();
        let text = serde_json::to_string_pretty(&tabs).map_err(json_error("browser_list_tabs"))?;
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    async fn switch_tab(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let tab_id = required_str(arguments.as_ref(), "tab_id", "browser_switch_tab")?;
        let state = match self.actor.switch_tab(tab_id.to_owned()).await {
            Ok(state) => state,
            Err(error) => return Ok(browser_tool_error("browser_switch_tab failed", error)),
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Switched to tab {tab_id}: {url}",
            url = state.url
        ))]))
    }

    async fn close_tab(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let tab_id = required_str(arguments.as_ref(), "tab_id", "browser_close_tab")?;
        let current_url = match self.actor.close_tab(tab_id.to_owned()).await {
            Ok(current_url) => current_url,
            Err(error) => return Ok(browser_tool_error("browser_close_tab failed", error)),
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Closed tab # {tab_id}, now on {current_url}"
        ))]))
    }

    async fn list_sessions(&self) -> Result<CallToolResult, ErrorData> {
        let session_url = match self.actor.list_sessions().await {
            Ok(session_url) => session_url,
            Err(error) => return Ok(browser_tool_error("browser_list_sessions failed", error)),
        };
        let Some(url) = session_url else {
            return Ok(CallToolResult::success(vec![ContentBlock::text(
                "No active browser sessions",
            )]));
        };
        let sessions = json!([
            {
                "session_id": SESSION_ID,
                "active": true,
                "current_url": url
            }
        ]);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&sessions).map_err(json_error("browser_list_sessions"))?,
        )]))
    }

    async fn close_session(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let session_id = required_str(arguments.as_ref(), "session_id", "browser_close_session")?;
        if session_id != SESSION_ID {
            return Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "Session {session_id} not found"
            ))]));
        }

        if let Err(error) = self.actor.close_session(session_id.to_owned()).await {
            return Ok(browser_tool_error("browser_close_session failed", error));
        }
        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Successfully closed session {SESSION_ID}"
        ))]))
    }

    async fn close_all(&self) -> Result<CallToolResult, ErrorData> {
        self.exec.stop().await;
        let had_session = match self.actor.close_all().await {
            Ok(had_session) => had_session,
            Err(error) => return Ok(browser_tool_error("browser_close_all failed", error)),
        };
        let message = if had_session {
            "Closed 1 sessions"
        } else {
            "No active sessions to close"
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(message)]))
    }
}

impl ServerHandler for BrowserUseMcpServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "browser-use",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(exec::instructions(
                &self.exec,
                &self.actor.policy(),
                bu_actor::attaches(),
            ))
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        let mut tools = low_level_tools();
        tools.retain(|tool| self.exec.lists(tool));
        future::ready(Ok(ListToolsResult::with_all_items(tools)))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        low_level_tools()
            .into_iter()
            .find(|tool| tool.name.as_ref() == name)
    }

    // rmcp's ServerHandler declares this as `-> impl Future`; keep the trait's
    // signature shape rather than an `async fn` desugaring.
    #[allow(clippy::manual_async_fn)]
    fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<CallToolResult, ErrorData>> + Send + '_ {
        // rmcp keeps running a handler whose client cancelled; it only sets this token.
        async move {
            let progress = context.meta.get_progress_token().map(|token| Progress {
                peer: context.peer.clone(),
                token,
            });
            self.call_until(request, progress, context.ct.cancelled_owned())
                .await
        }
    }
}

fn browser_tool_error(message: &'static str, error: anyhow::Error) -> CallToolResult {
    // A DevTools error names itself as its own cause.
    let mut causes: Vec<String> = error.chain().map(ToString::to_string).collect();
    causes.dedup();
    CallToolResult::error(vec![ContentBlock::text(format!(
        "{message}: {}",
        causes.join(": ")
    ))])
}

/// Nobody reads it: the client that cancelled has stopped waiting.
fn cancelled_result() -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text("Cancelled by the client.")])
}

fn json_error(message: &'static str) -> impl FnOnce(serde_json::Error) -> ErrorData {
    move |error| {
        ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            message,
            Some(json!({ "error": error.to_string() })),
        )
    }
}

/// Builds the configured provider through the shared CLI/MCP selection path.
async fn build_agent_llm(model: Option<String>) -> anyhow::Result<bu_llm::LlmProvider> {
    let config = bu_llm::LlmConfig::from_env_with_model_override(model)?;
    bu_llm::LlmProvider::from_config(config).await
}

/// Writes screenshot bytes to `path`, creating parent directories, and returns
/// the absolute path actually written. Relative paths resolve against the MCP
/// server's cwd — opaque to the caller — so the reply must name where the file
/// really landed rather than echo the argument back.
fn write_screenshot(path: &str, image: &[u8]) -> anyhow::Result<String> {
    let path = std::path::Path::new(path);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| anyhow::anyhow!("creating {}: {error}", parent.display()))?;
    }
    std::fs::write(path, image).map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
    let absolute = path
        .canonicalize()
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default().join(path));
    Ok(absolute.display().to_string())
}

/// An argument that is there and not null: some clients fill in every optional one with null.
fn given<'a>(arguments: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    arguments?.get(key).filter(|value| !value.is_null())
}

fn optional_str<'a>(arguments: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a str> {
    arguments
        .and_then(|args| args.get(key))
        .and_then(Value::as_str)
}

/// Character budget for the markdown fed to a single extraction request.
const EXTRACT_MARKDOWN_CHAR_LIMIT: usize = 30_000;
/// Several MCP clients cancel a call at 60 s and show no reason, so an extraction
/// that would take longer reports its own.
const EXTRACT_ANSWERS_WITHIN: Duration = Duration::from_secs(49);

/// Truncates markdown to `limit` characters on a char boundary, noting the cut.
fn cap_markdown(markdown: &str, limit: usize) -> String {
    if markdown.chars().count() <= limit {
        return markdown.to_owned();
    }
    let truncated: String = markdown.chars().take(limit).collect();
    format!("{truncated}\n\n[content truncated at {limit} characters]")
}

fn optional_bool(arguments: Option<&Map<String, Value>>, key: &str) -> Option<bool> {
    arguments
        .and_then(|args| args.get(key))
        .and_then(Value::as_bool)
}

fn optional_i64(arguments: Option<&Map<String, Value>>, key: &str) -> Option<i64> {
    arguments
        .and_then(|args| args.get(key))
        .and_then(Value::as_i64)
}

/// Typed text as a reply may show it. A secret field hides whatever it was given.
fn typed_text(text: &str, sensitive: bool) -> String {
    if sensitive {
        format!("<{} characters, hidden>", text.chars().count())
    } else {
        masked_typed_text(text)
    }
}

/// `shown` is what the field holds instead of `text`.
fn typed_message(index: usize, text: &str, sensitive: bool, shown: Option<&str>) -> String {
    let mut message = format!("Typed {} into element {index}", typed_text(text, sensitive));
    if let Some(shown) = shown {
        let shown = if sensitive || sensitive_key_name(text).is_some() {
            typed_text(shown, true)
        } else {
            let clipped = shown.chars().count() > 60;
            Value::from(prefix_chars(shown, 60) + if clipped { "…" } else { "" }).to_string()
        };
        message.push_str(&format!(" (field now shows {shown})"));
    }
    message
}

fn masked_typed_text(text: &str) -> String {
    if let Some(sensitive_key_name) = sensitive_key_name(text) {
        format!("<{sensitive_key_name}>")
    } else {
        format!("'{text}'")
    }
}

fn sensitive_key_name(text: &str) -> Option<&'static str> {
    if text.len() < 6 {
        return None;
    }

    if text
        .split_once('@')
        .is_some_and(|(_, domain)| domain.contains('.'))
    {
        return Some("email");
    }

    let credential_like = text.len() >= 16
        && text.chars().any(|char| char.is_ascii_digit())
        && text.chars().any(|char| char.is_ascii_alphabetic())
        && text.chars().any(|char| matches!(char, '.' | '-' | '_'));
    credential_like.then_some("credential")
}

fn prefix_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn required_str<'a>(
    arguments: Option<&'a Map<String, Value>>,
    key: &str,
    tool_name: &str,
) -> Result<&'a str, ErrorData> {
    optional_str(arguments, key).ok_or_else(|| {
        ErrorData::new(
            ErrorCode::INVALID_PARAMS,
            format!("{tool_name} requires a string {key} argument"),
            None,
        )
    })
}

fn required_usize(
    arguments: Option<&Map<String, Value>>,
    key: &str,
    tool_name: &str,
) -> Result<usize, ErrorData> {
    arguments
        .and_then(|args| args.get(key))
        .and_then(|value| match value {
            Value::Number(number) => number
                .as_u64()
                .and_then(|value| usize::try_from(value).ok()),
            _ => None,
        })
        .ok_or_else(|| {
            ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                format!("{tool_name} requires an unsigned integer {key} argument"),
                None,
            )
        })
}

/// Runs the browser-use MCP server over stdio.
///
/// Chromium is launched lazily on the first browser tool call. On clean exit
/// (stdio EOF) or SIGINT/SIGTERM we close the browser so multi-session hosts
/// (Codex, Claude, Grok) do not accumulate orphan Chromium processes and hit
/// EMFILE ("Too many open files").
pub async fn run_stdio_server() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let actor = server.actor.clone();
    let exec = server.exec.clone();

    // Signal path: hosts often kill MCP with SIGTERM without draining stdio.
    // Close Chromium before the process disappears so kill_on_drop is not the
    // only (and unreliable under SIGKILL) cleanup.
    {
        let shutdown_actor = actor.clone();
        let exec = exec.clone();
        tokio::spawn(async move {
            wait_for_shutdown_signal().await;
            exec.stop().await;
            if let Err(error) = shutdown_actor.shutdown().await {
                tracing::warn!(%error, "failed to close browser on signal");
            }
            // Force exit if the MCP service is stuck waiting on a dead transport.
            std::process::exit(0);
        });
    }

    let result = async {
        let (input, mut output) = stdio();
        let mut input = BufReader::new(input);
        let first = handshake::until_initialize(&mut input, &mut output).await?;
        let input = Cursor::new(first).chain(input);
        let service = server.serve((input, output)).await?;
        service.waiting().await?;
        anyhow::Ok(())
    }
    .await;
    exec.stop().await;
    if let Err(error) = actor.shutdown().await {
        tracing::warn!(%error, "failed to close browser after MCP stdio end");
    }
    result
}

/// Resolves when the process should tear down (Ctrl-C / SIGINT / SIGTERM).
async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = match signal(SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        let mut sigint = match signal(SignalKind::interrupt()) {
            Ok(signal) => signal,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = sigterm.recv() => {}
            _ = sigint.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Returns the 15 low-level browser-use tools exposed by the MVP server.
#[cfg(test)]
mod tests;
