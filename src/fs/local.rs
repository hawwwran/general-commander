//! The local disk.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use super::{Backend, Entry, Progress, pump};
use crate::spawn;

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
                kind: None,
                name: item.file_name(),
                is_dir: metadata.as_ref().is_some_and(fs::Metadata::is_dir),
                is_link: item.file_type().is_ok_and(|kind| kind.is_symlink()),
                size: metadata.as_ref().map_or(0, fs::Metadata::len),
                // By the bit alone: looking into each file for what a program starts
                // with, as running one does, would read the whole folder's files.
                executable: metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.is_file() && metadata.mode() & 0o111 != 0),
                protected: metadata.as_ref().is_some_and(|metadata| {
                    Who::running().is_some_and(|who| !who.may_write(metadata))
                }),
                mode: metadata.as_ref().map(|metadata| metadata.mode() & 0o7777),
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

    fn has_file(&self, path: &Path) -> io::Result<bool> {
        match path.symlink_metadata() {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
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
            let mut command = Command::new("gio");
            command.arg("trash").args(batch);
            spawn::checked(command)?;
        }
        Ok(())
    }
}

/// Who the app runs as, for telling what it may write.
struct Who {
    user: u32,
    groups: Vec<u32>,
}

impl Who {
    /// None where the system does not say, and then nothing counts as protected.
    fn running() -> Option<&'static Self> {
        static WHO: OnceLock<Option<Who>> = OnceLock::new();
        WHO.get_or_init(|| Self::parse(&fs::read_to_string("/proc/self/status").ok()?))
            .as_ref()
    }

    /// From the kernel's status of the process, which has the ids the permissions are
    /// checked against in the second column of its `Uid:` and `Gid:` lines:
    ///
    /// ```text
    /// Uid:    1000    1000    1000    1000
    /// Gid:    1000    1000    1000    1000
    /// Groups: 4 27 1000
    /// ```
    fn parse(status: &str) -> Option<Self> {
        let ids = |key: &str| {
            let line = status.lines().find_map(|line| line.strip_prefix(key))?;
            Some(line.split_whitespace().filter_map(|id| id.parse().ok()))
        };
        let user = ids("Uid:")?.nth(1)?;
        let mut groups: Vec<u32> = ids("Groups:")?.collect();
        groups.push(ids("Gid:")?.nth(1)?);
        Some(Self { user, groups })
    }

    /// By the permission bits, as the kernel goes through them: the owner's, else the
    /// group's, else the others'. Not what an access list or a read-only disk adds.
    fn may_write(&self, metadata: &fs::Metadata) -> bool {
        let bit = if self.user == 0 {
            return true;
        } else if metadata.uid() == self.user {
            0o200
        } else if self.groups.contains(&metadata.gid()) {
            0o020
        } else {
            0o002
        };
        metadata.mode() & bit != 0
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn the_ids_of_the_process_are_read_from_its_status() {
        let status = "Name:\tapp\nUid:\t1000\t1001\t1000\t1000\nGid:\t50\t51\t50\t50\n\
                      Groups:\t4 27 \nVmPeak:\t1 kB\n";
        let who = Who::parse(status).unwrap();
        assert_eq!(who.user, 1001);
        assert_eq!(who.groups, [4, 27, 51]);
        assert!(Who::parse("Name:\tapp\n").is_none());
    }

    #[test]
    fn a_listing_tells_what_can_be_run_and_what_cannot_be_changed() {
        let dir = TestDir::new();
        let file = |name: &str, mode: u32| {
            let path = dir.path().join(name);
            fs::write(&path, b"x").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        };
        file("plain.txt", 0o644);
        file("script.sh", 0o755);
        file("locked.txt", 0o444);
        file(".hidden", 0o644);
        fs::create_dir(dir.path().join("folder")).unwrap();

        let mut entries = Local.list(dir.path()).unwrap();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let seen: Vec<_> = entries
            .iter()
            .map(|entry| {
                let name = entry.name.to_str().unwrap();
                (name, entry.executable, entry.protected, entry.is_hidden())
            })
            .collect();
        // Root may write everything, so nothing is protected for it.
        let locked = Who::running().is_some_and(|who| who.user != 0);
        assert_eq!(
            seen,
            [
                (".hidden", false, false, true),
                ("folder", false, false, false),
                ("locked.txt", false, locked, false),
                ("plain.txt", false, false, false),
                ("script.sh", true, false, false),
            ]
        );
    }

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
