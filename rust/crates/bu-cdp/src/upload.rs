//! Puts local files on a page's file input.

use std::path::PathBuf;

use anyhow::{anyhow, bail, ensure, Context, Result};
use chromiumoxide::cdp::{
    browser_protocol::dom::SetFileInputFilesParams,
    js_protocol::runtime::{EvaluateParams, RemoteObjectId},
};
use serde_json::Value;

use crate::{discovery::expand_tilde, BrowserPage};

/// Which file input takes the files.
#[derive(Debug, Clone, Copy)]
pub enum FileInput<'a> {
    /// A backend node id from the selector map.
    Node(i64),
    /// The first match in the page, its open shadow roots and same-origin frames.
    Selector(&'a str),
}

/// The files that were set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadOutcome {
    /// Absolute paths, in the order given.
    pub files: Vec<PathBuf>,
    /// Whether the input still holds them. Many uploaders take the files in their
    /// change handler and empty the input again.
    pub held: bool,
}

const FIND: &str = "(selector => { \
    const find = root => { let hit = root.querySelector(selector); \
        for (const el of root.querySelectorAll('*')) \
            hit ||= (el.shadowRoot && find(el.shadowRoot)) \
                || (el.contentDocument && find(el.contentDocument)); \
        return hit; }; \
    return find(document); })";

impl BrowserPage {
    /// Sets `paths` on a file input and checks that the browser could read them.
    pub async fn upload_files(
        &self,
        input: FileInput<'_>,
        paths: &[String],
    ) -> Result<UploadOutcome> {
        let files = local_files(paths)?;
        let input = match input {
            FileInput::Node(backend_node_id) => self.node_object(backend_node_id).await?,
            FileInput::Selector(selector) => self.find_object(selector).await?,
        };
        let set = SetFileInputFilesParams::builder()
            .files(files.iter().map(|file| file.to_string_lossy()))
            .object_id(input.clone())
            .build()
            .map_err(|error| anyhow!("invalid upload: {error}"))?;
        self.page
            .execute(set)
            .await
            .context("the browser refused the files")?;

        // A page that navigates on change cannot be asked any more.
        let sizes = "function() { return Array.from(this.files || [], file => file.size) }";
        let held = self.call_on(&input, sizes, &[]).await.unwrap_or_default();
        let held = held.as_array().cloned().unwrap_or_default();
        self.release_objects().await;
        let wanted = files
            .iter()
            .map(|file| Ok(Value::from(std::fs::metadata(file)?.len())))
            .collect::<Result<Vec<_>>>()?;
        if !held.is_empty() && held != wanted {
            bail!(
                "the input holds files of {held:?} bytes instead of {wanted:?}: it takes only one \
                 file, or the browser runs on another machine and cannot read local paths"
            );
        }
        Ok(UploadOutcome {
            files,
            held: !held.is_empty(),
        })
    }

    async fn find_object(&self, selector: &str) -> Result<RemoteObjectId> {
        let expression = format!("{FIND}({})", Value::from(selector));
        let found = self
            .page
            .execute(EvaluateParams::new(expression))
            .await
            .context("failed to look up the selector")?;
        if let Some(exception) = &found.exception_details {
            bail!("{}", crate::input::exception_text(exception));
        }
        found
            .result
            .result
            .object_id
            .with_context(|| format!("no element for {selector}"))
    }
}

/// Chrome takes any string as a path and holds an empty file when it is wrong.
fn local_files(paths: &[String]) -> Result<Vec<PathBuf>> {
    paths
        .iter()
        .map(|path| {
            let file = std::path::absolute(expand_tilde(path))
                .with_context(|| format!("{path:?} is not a file"))?;
            ensure!(
                file.is_file(),
                "{path:?} is not a file ({})",
                file.display()
            );
            Ok(file)
        })
        .collect()
}
