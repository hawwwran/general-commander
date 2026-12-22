//! The local disk.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{Backend, Entry, Progress, pump};

/// Paths handed to one `gio trash`, well under the limit of a command line.
const TRASH_AT_ONCE: usize = 200;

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
                is_link: item.file_type().is_ok_and(|kind| kind.is_symlink()),
                size: metadata.as_ref().map_or(0, fs::Metadata::len),
                modified: metadata.and_then(|metadata| metadata.modified().ok()),
            });
        }
        Ok(entries)
    }

    fn local_path(&self, path: &Path) -> Option<PathBuf> {
        Some(path.to_owned())
    }

    fn read(&self, path: &Path, sink: &mut dyn Write, progress: Progress) -> io::Result<()> {
        pump(&mut File::open(path)?, sink, progress)
    }

    fn write(&self, path: &Path, source: &mut dyn Read, progress: Progress) -> io::Result<()> {
        pump(source, &mut File::create(path)?, progress)
    }

    fn make_dir(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn has_trash(&self) -> bool {
        true
    }

    fn trash(&self, paths: &[PathBuf]) -> io::Result<()> {
        for batch in paths.chunks(TRASH_AT_ONCE) {
            let output = Command::new("gio")
                .arg("trash")
                .args(batch)
                .stdin(Stdio::null())
                .output()?;
            if !output.status.success() {
                let said = String::from_utf8_lossy(&output.stderr);
                return Err(io::Error::other(said.trim().to_owned()));
            }
        }
        Ok(())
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
            .map(|entry| (entry.name.to_str().unwrap(), entry.is_dir, entry.is_link))
            .collect();
        assert_eq!(
            seen,
            [
                ("broken", false, true),
                ("notes.txt", false, false),
                ("sub", true, false),
                ("to-sub", true, true),
            ]
        );
        assert_eq!(entries[1].size, 5);
    }

    #[test]
    fn a_missing_directory_is_an_error() {
        let dir = TestDir::new();
        assert!(Local.list(&dir.path().join("nowhere")).is_err());
    }
}
