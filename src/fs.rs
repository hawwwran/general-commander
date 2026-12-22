//! What a pane lists and the file operations act on: a tree of directories behind a
//! [`Backend`]. The local disk is one backend and an FTP server another; what lists and
//! copies does not know which one it talks to.

pub mod ftp;
pub mod local;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: OsString,
    /// Of what a link points to, when it is one.
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Told the bytes moved since it was last called. Its error stops the transfer, which is
/// how the user's Cancel gets through.
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> io::Result<()>;

/// Every call blocks, so callers run it through [`off_thread`].
pub trait Backend: Send + Sync + fmt::Debug {
    /// What stands before the path in a pane's header; empty for the local disk. Two
    /// backends with the same label show the same tree.
    fn label(&self) -> String;

    /// What the user should know about the location while it is shown, in a few words.
    fn caution(&self) -> Option<&'static str> {
        None
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>>;

    /// Where `path` is on the local disk, for a backend whose files are there.
    fn local_path(&self, path: &Path) -> Option<PathBuf>;

    /// Writes the file's content into `sink`.
    fn read(&self, path: &Path, sink: &mut dyn Write, progress: Progress) -> io::Result<()>;

    /// Makes the file, or replaces it, with what `source` gives.
    fn write(&self, path: &Path, source: &mut dyn Read, progress: Progress) -> io::Result<()>;

    fn make_dir(&self, path: &Path) -> io::Result<()>;

    /// Removes a file, or a link without what it points to.
    fn remove_file(&self, path: &Path) -> io::Result<()>;

    /// Removes a directory that is empty.
    fn remove_dir(&self, path: &Path) -> io::Result<()>;

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Whether [`Backend::trash`] can take files, from where the user can get them back.
    fn has_trash(&self) -> bool {
        false
    }

    fn trash(&self, _paths: &[PathBuf]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this location has no trash",
        ))
    }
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

    /// Whether the directory is on the local disk.
    pub fn is_local(&self) -> bool {
        self.backend.local_path(&self.dir).is_some()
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

    pub fn same_tree(&self, other: &Self) -> bool {
        self.backend.label() == other.backend.label()
    }

    fn at(&self, dir: PathBuf) -> Self {
        Self {
            backend: Arc::clone(&self.backend),
            dir,
        }
    }
}

/// Copies all of `source` into `sink`, telling `progress` after each piece.
pub fn pump(source: &mut dyn Read, sink: &mut dyn Write, progress: Progress) -> io::Result<()> {
    let mut piece = vec![0u8; 64 * 1024];
    loop {
        let count = match source.read(&mut piece) {
            Ok(0) => return Ok(()),
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        sink.write_all(&piece[..count])?;
        progress(count as u64)?;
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
