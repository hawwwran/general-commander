//! Copies of remote files on the local disk, for what works on local files only: the
//! viewer, the editor, the application a file opens in. They live in a directory of this
//! run of the app, in the user's cache, that nobody else can read, and go when the app
//! ends.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const SESSION: &str = "session-";

/// A path for a copy named `name`, in a new directory of its own: two files of one name
/// do not meet, and the copy keeps the name its application goes by.
pub fn file(name: &OsStr) -> io::Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = Path::new(name)
        .file_name()
        .ok_or_else(|| io::Error::other("The file has no name to keep it under"))?;
    let dir = session()?.join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
    private().create(&dir)?;
    Ok(dir.join(name))
}

/// Removes a copy that is not needed any more, with its directory.
pub fn discard(file: &Path) {
    if let Some(dir) = file.parent().filter(|dir| dir.starts_with(base())) {
        let _ = fs::remove_dir_all(dir);
    }
}

/// Removes the copies of this run, and of runs that ended without doing so.
pub fn clean() {
    let _ = fs::remove_dir_all(base().join(format!("{SESSION}{}", std::process::id())));
    let Ok(sessions) = fs::read_dir(base()) else {
        return;
    };
    for session in sessions.flatten() {
        let name = session.file_name();
        let pid = name.to_str().and_then(|name| name.strip_prefix(SESSION));
        if pid.is_some_and(|pid| !Path::new("/proc").join(pid).exists()) {
            let _ = fs::remove_dir_all(session.path());
        }
    }
}

fn base() -> PathBuf {
    // The tests keep out of the user's cache.
    if cfg!(test) {
        return std::env::temp_dir().join("general-commander-test-scratch");
    }
    let cache = match std::env::var_os("XDG_CACHE_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => std::env::home_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join(".cache"),
    };
    cache.join("general-commander")
}

fn session() -> io::Result<PathBuf> {
    let dir = base().join(format!("{SESSION}{}", std::process::id()));
    private().recursive(true).create(&dir)?;
    Ok(dir)
}

fn private() -> DirBuilder {
    let mut builder = DirBuilder::new();
    builder.mode(0o700);
    builder
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_copy_gets_a_private_directory_of_its_own_and_keeps_its_name() {
        let first = file(OsStr::new("notes.txt")).unwrap();
        let second = file(OsStr::new("notes.txt")).unwrap();
        assert_ne!(first, second);
        assert_eq!(first.file_name(), Some(OsStr::new("notes.txt")));
        let dir = first.parent().unwrap();
        assert_eq!(
            fs::metadata(dir).unwrap().permissions().mode() & 0o777,
            0o700
        );

        fs::write(&first, b"copy").unwrap();
        discard(&first);
        discard(&second);
        assert!(!dir.exists());
        assert!(file(OsStr::new("..")).is_err());
    }
}
