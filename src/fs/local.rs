//! The local disk.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{Backend, Entry};

#[derive(Debug)]
pub struct Local;

impl Backend for Local {
    fn label(&self) -> String {
        String::new()
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        let mut entries = Vec::new();
        for item in fs::read_dir(dir)? {
            let item = item?;
            // Through symlinks, so that a link to a directory can be entered. A link to
            // nothing lists as an empty file.
            let metadata = fs::metadata(item.path()).ok();
            entries.push(Entry {
                name: item.file_name(),
                is_dir: metadata.as_ref().is_some_and(fs::Metadata::is_dir),
                size: metadata.as_ref().map_or(0, fs::Metadata::len),
                modified: metadata.and_then(|metadata| metadata.modified().ok()),
            });
        }
        Ok(entries)
    }

    fn local_path(&self, path: &Path) -> Option<PathBuf> {
        Some(path.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn lists_files_directories_and_links() {
        let dir = TestDir::new();
        fs::write(dir.path().join("notes.txt"), b"hello").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("sub"), dir.path().join("to-sub")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("gone"), dir.path().join("broken")).unwrap();

        let mut entries = Local.list(dir.path()).unwrap();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let seen: Vec<_> = entries
            .iter()
            .map(|entry| (entry.name.to_str().unwrap(), entry.is_dir, entry.size))
            .collect();
        assert_eq!(seen[0], ("broken", false, 0));
        assert_eq!(seen[1], ("notes.txt", false, 5));
        assert_eq!((seen[2].0, seen[2].1), ("sub", true));
        assert_eq!((seen[3].0, seen[3].1), ("to-sub", true));
    }

    #[test]
    fn a_missing_directory_is_an_error() {
        let dir = TestDir::new();
        assert!(Local.list(&dir.path().join("nowhere")).is_err());
    }
}
