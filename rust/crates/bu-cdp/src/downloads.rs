//! Where a browser launched here saves files, and what the caller is told of them.
//!
//! The directory holds as long as the connection that set it: when that one closes, Chrome goes back
//! to the user's own download folder. So only the session sets it, never a second connection.
//!
//! Chrome saves each file as its guid, because with the site's own name a second `invoice.pdf` would
//! overwrite the first.

use std::{
    fs::{self, DirBuilder},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, Context, Result};
use chromiumoxide::cdp::browser_protocol::browser::{
    DownloadProgressState, EventDownloadProgress, EventDownloadWillBegin,
    SetDownloadBehaviorBehavior, SetDownloadBehaviorParams,
};
use futures_util::StreamExt;

use crate::BrowserSession;

const MAX_NAME_BYTES: usize = 255;

/// A private directory for downloads, for one browser after another. Clones share it.
#[derive(Debug, Clone)]
pub struct Downloads(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    dir: PathBuf,
    /// Those the caller has not heard the end of, oldest first.
    files: Mutex<Vec<Download>>,
}

#[derive(Debug)]
struct Download {
    guid: String,
    name: String,
    /// The caller knows that it is running.
    announced: bool,
    /// The line that tells how it ended.
    end: Option<String>,
}

impl Downloads {
    /// Makes the directory, readable only by this user.
    pub fn create() -> Result<Self> {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = format!("browser-use-downloads-{}-{nonce:x}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .with_context(|| {
                format!("failed to create the download directory {}", dir.display())
            })?;
        Ok(Self(Arc::new(Shared {
            dir,
            files: Mutex::default(),
        })))
    }

    pub fn dir(&self) -> &Path {
        &self.0.dir
    }

    /// Whether `file` in the directory is a download that has not ended.
    pub fn is_running(&self, file: &str) -> bool {
        file.ends_with(".crdownload")
            || self
                .files()
                .iter()
                .any(|download| download.end.is_none() && download.guid == file)
    }

    /// One line for each download that ended since the last call, and once for one that still runs.
    pub fn take_notices(&self) -> Vec<String> {
        let mut lines = Vec::new();
        self.files().retain_mut(|download| {
            if let Some(end) = download.end.take() {
                lines.push(end);
                return false;
            }
            if !std::mem::replace(&mut download.announced, true) {
                lines.push(format!(
                    "[download still running: {}; a later reply names its file]",
                    download.name
                ));
            }
            true
        });
        lines
    }

    /// Removes the directory if it holds nothing, and says whether it did.
    pub fn remove_if_empty(&self) -> bool {
        fs::remove_dir(self.dir()).is_ok()
    }

    fn files(&self) -> MutexGuard<'_, Vec<Download>> {
        self.0.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin(&self, event: &EventDownloadWillBegin) {
        self.files().push(Download {
            guid: event.guid.clone(),
            name: event.suggested_filename.clone(),
            announced: false,
            end: None,
        });
    }

    fn progress(&self, event: &EventDownloadProgress) {
        let mut files = self.files();
        let Some(download) = files.iter_mut().find(|file| file.guid == event.guid) else {
            return;
        };
        match event.state {
            DownloadProgressState::InProgress => {}
            DownloadProgressState::Canceled => download.fail(),
            DownloadProgressState::Completed => {
                let path = finish(self.dir(), &download.guid, &download.name);
                let path = path.unwrap_or_else(|error| {
                    tracing::warn!(%error, "a download keeps its temporary name");
                    self.dir().join(&download.guid)
                });
                download.end = Some(format!("[download saved: {}]", path.display()));
            }
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // Only an empty one: the caller was given the paths of the files in the others.
        let _ = fs::remove_dir(&self.dir);
    }
}

impl Download {
    fn fail(&mut self) {
        self.end = Some(format!("[download did not finish: {}]", self.name));
    }
}

impl BrowserSession {
    /// From now on the browser saves every download to `downloads`. For a browser launched here only:
    /// where someone else's saves files is up to them.
    pub async fn save_downloads(&self, downloads: &Downloads) -> Result<()> {
        let browser = self.browser.lock().await;
        let mut begun = browser.event_listener::<EventDownloadWillBegin>().await?;
        let mut progress = browser.event_listener::<EventDownloadProgress>().await?;
        let params = SetDownloadBehaviorParams::builder()
            .behavior(SetDownloadBehaviorBehavior::AllowAndName)
            .download_path(downloads.dir().to_string_lossy())
            .events_enabled(true)
            .build()
            .map_err(|error| anyhow!("invalid download directory: {error}"))?;
        browser
            .execute(params)
            .await
            .context("failed to set the download directory")?;
        let downloads = downloads.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    // The start of a download is known before its end.
                    biased;
                    Some(event) = begun.next() => downloads.begin(&event),
                    event = progress.next() => match event {
                        Some(event) => downloads.progress(&event),
                        None => break,
                    },
                }
            }
            // The browser is gone, and what it was still saving with it.
            let mut files = downloads.files();
            let running = files.iter_mut().filter(|file| file.end.is_none());
            running.for_each(Download::fail);
        });
        Ok(())
    }
}

/// Gives the finished file `<dir>/<guid>` its suggested name, or `name (1).ext` when that is taken.
fn finish(dir: &Path, guid: &str, name: &str) -> io::Result<PathBuf> {
    let saved = dir.join(guid);
    // The page chose the name: only its last component counts.
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    if matches!(name, "" | "." | "..") {
        return Ok(saved);
    }
    for attempt in 0..10_000 {
        let path = dir.join(numbered(name, attempt));
        // A hard link fails when the name exists, so two downloads can never take the same one.
        match fs::hard_link(&saved, &path) {
            Ok(()) => return fs::remove_file(&saved).map(|()| path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(saved)
}

fn numbered(name: &str, attempt: usize) -> String {
    let (stem, suffix) = match name.rfind('.') {
        // A longer "extension" is part of a long name.
        Some(at) if at > 0 && name.len() - at <= 32 => name.split_at(at),
        _ => (name, ""),
    };
    let tail = match attempt {
        0 => suffix.to_owned(),
        _ => format!(" ({attempt}){suffix}"),
    };
    let mut room = stem.len().min(MAX_NAME_BYTES - tail.len());
    while !stem.is_char_boundary(room) {
        room -= 1;
    }
    format!("{}{tail}", &stem[..room])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeated_name_never_overwrites_and_a_path_stays_inside() {
        let downloads = Downloads::create().unwrap();
        let dir = downloads.dir();
        let names = [
            ("a", "invoice.txt", "invoice.txt"),
            ("b", "invoice.txt", "invoice (1).txt"),
            ("c", "../../evil.sh", "evil.sh"),
            ("d", "..", "d"),
        ];
        for (guid, suggested, expected) in names {
            fs::write(dir.join(guid), guid).unwrap();
            let path = finish(dir, guid, suggested).unwrap();
            assert_eq!(path, dir.join(expected));
            assert_eq!(fs::read_to_string(path).unwrap(), guid);
        }
        let long = numbered(&format!("{}.pdf", "é".repeat(300)), 1);
        assert!(long.len() <= 255 && long.ends_with("é (1).pdf"), "{long}");
        assert!(finish(dir, "missing", "x").is_err());
        assert!(!downloads.remove_if_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_running_download_is_announced_once_and_then_its_end() {
        let downloads = Downloads::create().unwrap();
        let begin = |guid: &str| {
            downloads.begin(&EventDownloadWillBegin {
                frame_id: String::new().into(),
                guid: guid.into(),
                url: String::new(),
                suggested_filename: format!("{guid}.csv"),
            })
        };
        let progress = |guid: &str, state| {
            downloads.progress(&EventDownloadProgress {
                guid: guid.into(),
                total_bytes: 1.0,
                received_bytes: 1.0,
                state,
            })
        };
        begin("a");
        progress("a", DownloadProgressState::InProgress);
        begin("b");
        assert!(downloads.is_running("a") && downloads.is_running("x.crdownload"));
        assert_eq!(
            downloads.take_notices(),
            [
                "[download still running: a.csv; a later reply names its file]",
                "[download still running: b.csv; a later reply names its file]"
            ]
        );
        assert!(downloads.take_notices().is_empty());
        fs::write(downloads.dir().join("a"), "x").unwrap();
        progress("a", DownloadProgressState::Completed);
        progress("b", DownloadProgressState::Canceled);
        assert!(!downloads.is_running("a"));
        let saved = downloads.dir().join("a.csv");
        assert_eq!(
            downloads.take_notices(),
            [
                format!("[download saved: {}]", saved.display()),
                "[download did not finish: b.csv]".to_owned()
            ]
        );
        assert!(downloads.take_notices().is_empty());
        fs::remove_file(saved).unwrap();
        let dir = downloads.dir().to_owned();
        drop(downloads);
        assert!(!dir.exists());
    }
}
