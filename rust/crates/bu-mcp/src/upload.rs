//! `browser_upload_file`.

use rmcp::{
    model::{CallToolResult, ContentBlock, ErrorCode},
    ErrorData,
};
use serde_json::{Map, Value};

use crate::{browser_tool_error, given, optional_str, required_usize, BrowserUseMcpServer};

const TOOL: &str = "browser_upload_file";

impl BrowserUseMcpServer {
    pub(crate) async fn upload_file(
        &self,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        let invalid =
            |text: &str| ErrorData::new(ErrorCode::INVALID_PARAMS, format!("{TOOL} {text}"), None);
        let arguments = arguments.as_ref();
        let paths = arguments
            .and_then(|args| args.get("paths"))
            .and_then(Value::as_array)
            .filter(|paths| !paths.is_empty())
            .and_then(|paths| {
                paths
                    .iter()
                    .map(|path| path.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or_else(|| invalid("requires paths, a non-empty list of file paths"))?;
        let selector = optional_str(arguments, "selector").map(str::to_owned);
        let has_index = given(arguments, "index").is_some();
        if has_index == selector.is_some() {
            return Err(invalid("requires exactly one of index or selector"));
        }
        let index = has_index
            .then(|| required_usize(arguments, "index", TOOL))
            .transpose()?;
        let target = match (&index, &selector) {
            (Some(index), _) => format!("element {index}"),
            (None, selector) => selector.clone().unwrap_or_default(),
        };

        let done = match self.actor.upload_files(index, selector, paths).await {
            Ok(done) => done,
            Err(error) => return Ok(browser_tool_error("browser_upload_file failed", error)),
        };
        let files: Vec<String> = done
            .files
            .iter()
            .map(|file| file.display().to_string())
            .collect();
        let mut message = format!("Set {} on {target}", files.join(", "));
        if !done.held {
            message.push_str(
                " (the page then emptied the input, as uploaders do once they take a file; check \
                 that it shows the upload)",
            );
        }
        if done.others > 0 {
            message.push_str(&format!(
                " (the page also kept {} file(s) it already had)",
                done.others
            ));
        }
        Ok(CallToolResult::success(vec![ContentBlock::text(message)]))
    }
}
