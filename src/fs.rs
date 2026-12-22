//! What a pane lists and the file operations act on: a tree of directories behind a
//! [`Backend`]. The local disk is one backend; nothing outside this module knows which
//! one it talks to.

pub mod local;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: OsString,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Every call blocks, so callers run it through [`off_thread`].
pub trait Backend: Send + Sync + fmt::Debug {
    /// What stands before the path in a pane's header; empty for the local disk.
    fn label(&self) -> String;

    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>>;

    /// Where `path` is on the local disk, for a backend whose files are there.
    fn local_path(&self, path: &Path) -> Option<PathBuf>;
}

/// A directory of a backend.
#[derive(Debug, Clone)]
pub struct Location {
    pub backend: Arc<dyn Backend>,
    pub dir: PathBuf,
}

impl Location {
    pub fn local(dir: PathBuf) -> Self {
        Self {
            backend: Arc::new(local::Local),
            dir,
        }
    }

    pub fn title(&self) -> String {
        format!("{}{}", self.backend.label(), self.dir.display())
    }

    pub fn parent(&self) -> Option<Self> {
        self.dir.parent().map(|dir| self.at(dir.to_owned()))
    }

    pub fn child(&self, name: &OsStr) -> Self {
        self.at(self.dir.join(name))
    }

    fn at(&self, dir: PathBuf) -> Self {
        Self {
            backend: Arc::clone(&self.backend),
            dir,
        }
    }
}

/// Runs blocking work on Tokio's blocking pool, off the thread that draws.
pub async fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, String> {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done.map_err(|err| err.to_string()),
        Err(err) => Err(err.to_string()),
    }
}
