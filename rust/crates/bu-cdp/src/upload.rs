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
    /// How many other files it holds, as when a page adds each pick to the earlier ones.
    pub others: usize,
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
        let held: Vec<u64> = serde_json::from_value(held).unwrap_or_default();
        self.release_objects().await;
        let wanted = files
            .iter()
            .map(|file| Ok(std::fs::metadata(file)?.len()))
            .collect::<Result<Vec<_>>>()?;
        Ok(UploadOutcome {
            files,
            held: !held.is_empty(),
            others: files_beside(&held, &wanted)?,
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

/// How many files an input holds besides those just sent, given their sizes. An empty input is no
/// failure: the page has taken the files.
fn files_beside(held: &[u64], wanted: &[u64]) -> Result<usize> {
    let mut others = held.to_vec();
    let missing = wanted
        .iter()
        .filter(
            |size| match others.iter().position(|other| other == *size) {
                Some(at) => {
                    others.swap_remove(at);
                    false
                }
                None => true,
            },
        )
        .count();
    if held.is_empty() || missing == 0 {
        return Ok(others.len());
    }
    ensure!(
        others.is_empty(),
        "the browser could not read the files: it probably runs on another machine, where these \
         paths do not exist"
    );
    bail!(
        "the input took only {} of {} files; it may accept just one at a time",
        held.len(),
        wanted.len()
    )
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

#[cfg(test)]
mod tests {
    use super::files_beside;

    #[test]
    fn an_upload_fails_only_when_a_file_sent_is_missing() {
        for (held, wanted, others) in [
            (&[11][..], &[11][..], 0),
            (&[], &[11], 0),
            (&[1, 4], &[4], 1),
            (&[4, 4, 4], &[4], 2),
        ] {
            assert_eq!(files_beside(held, wanted).unwrap(), others, "{held:?}");
        }
        for (held, wanted, why) in [
            (&[3][..], &[3, 3][..], "took only 1 of 2 files"),
            (&[0], &[11], "another machine"),
            (&[1, 0], &[11], "another machine"),
        ] {
            let error = files_beside(held, wanted).unwrap_err().to_string();
            assert!(error.contains(why), "{held:?}: {error}");
        }
    }
}
