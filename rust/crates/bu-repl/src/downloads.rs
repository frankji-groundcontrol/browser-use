//! `downloads/` in the agent's workspace: a link to the directory that the server's browser saves to,
//! which also holds the files of earlier runs.

use std::{fs, os::unix::fs::symlink, path::Path, time::SystemTime};

use serde_json::{json, Value};

/// Makes `link` lead to `dir`, unless a cell has put files of its own there.
pub(crate) fn link(dir: &Path, link: &Path) {
    if fs::read_link(link).is_ok_and(|to| to == dir) {
        return;
    }
    // The empty directory made for every worker, or a link to a directory that is gone.
    let _ = fs::remove_file(link);
    let _ = fs::remove_dir(link);
    if let Err(error) = symlink(dir, link) {
        tracing::warn!(%error, "the workspace does not show the downloads");
    }
}

/// The files in `dir` written after `start`: name, size and path.
pub(crate) fn since(dir: &Path, start: SystemTime) -> Vec<Value> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut files: Vec<_> = entries
        .filter_map(|file| {
            let about = file.metadata().ok()?;
            let new = about.modified().ok()? >= start;
            new.then(|| {
                (
                    file.file_name().to_string_lossy().into_owned(),
                    about.len(),
                    file.path(),
                )
            })
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|(name, size, path)| json!({ "name": name, "size": size, "path": path }))
        .collect()
}
