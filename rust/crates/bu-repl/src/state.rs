//! The REPL's private directory: the worker script, cell output, screenshots and downloads.

use std::{
    fs::{self, DirBuilder},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::downloads;

#[derive(Debug)]
pub(crate) struct StateDir(PathBuf, SystemTime);

impl StateDir {
    pub fn create() -> io::Result<Self> {
        let now = SystemTime::now();
        let mut nonce = now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        loop {
            let name = format!("browser-use-repl-{}-{nonce:x}", std::process::id());
            let path = std::env::temp_dir().join(name);
            // Only the user may read it, and never a directory somebody else prepared.
            match DirBuilder::new().mode(0o700).create(&path) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => nonce += 1,
                created => return created.map(|()| Self(path, now)),
            }
        }
    }

    /// Puts everything the worker needs in place. Before each start: macOS clears files that were
    /// idle for days out of the temporary directory, and a server can run for weeks.
    pub fn prepare(&self) -> io::Result<()> {
        fs::create_dir_all(self.0.join("cells"))?;
        // Can be a link by now, and to a directory that the system has cleared out.
        let _ = fs::create_dir_all(self.downloads());
        fs::write(self.script(), include_str!("worker.py"))
    }

    /// Removes what holds no result. Screenshots, downloads and long output stay: the model was
    /// given their paths.
    pub fn clean(&self) {
        let _ = fs::remove_file(self.script());
        if downloads::since(&self.downloads(), self.1).is_empty() {
            let _ = fs::remove_file(self.downloads());
        }
        for dir in [self.0.join("cells"), self.downloads(), self.0.clone()] {
            let _ = fs::remove_dir(dir);
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn created(&self) -> SystemTime {
        self.1
    }

    pub fn script(&self) -> PathBuf {
        self.0.join("worker.py")
    }

    pub fn downloads(&self) -> PathBuf {
        self.0.join("downloads")
    }

    pub fn cell_output(&self, n: u64) -> PathBuf {
        self.0.join("cells").join(format!("{n:04}.txt"))
    }
}

impl Drop for StateDir {
    fn drop(&mut self) {
        self.clean();
    }
}
