//! Remote files that are open in the user's editor. The editor works on a local copy;
//! when it saves, the copy goes back to the server.
//!
//! A save is seen by the copy's modification time. A time that changed is uploaded once
//! it has stayed the same from one look to the next, so that a file the editor is still
//! writing is not sent half done.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::fs::Location;

#[derive(Default)]
pub struct Edits(Vec<Edit>);

struct Edit {
    copy: PathBuf,
    /// The folder the file is in, on its server.
    home: Location,
    remote: PathBuf,
    uploaded: Option<SystemTime>,
    seen: Option<SystemTime>,
}

/// A copy to send back.
#[derive(Debug, Clone)]
pub struct Upload {
    copy: PathBuf,
    home: Location,
    remote: PathBuf,
}

impl Edits {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// From now on `copy` goes to `remote` in `home` when it is saved. A file that is
    /// opened again is watched through its newest copy only.
    pub fn watch(&mut self, copy: PathBuf, home: Location, remote: PathBuf) {
        self.0
            .retain(|edit| !(edit.remote == remote && edit.home.same_tree(&home)));
        let now = modified(&copy);
        self.0.push(Edit {
            copy,
            home,
            remote,
            uploaded: now,
            seen: now,
        });
    }

    /// Looks at the copies and gives the ones that were saved since the last look but
    /// one. To be called every second or two.
    pub fn saved(&mut self) -> Vec<Upload> {
        let mut uploads = Vec::new();
        for edit in &mut self.0 {
            let now = modified(&edit.copy);
            if now.is_some() && now != edit.uploaded && now == edit.seen {
                edit.uploaded = now;
                uploads.push(Upload {
                    copy: edit.copy.clone(),
                    home: edit.home.clone(),
                    remote: edit.remote.clone(),
                });
            }
            edit.seen = now;
        }
        uploads
    }
}

impl Upload {
    /// Blocks until the copy is on the server; gives the folder it went to.
    pub fn send(self) -> io::Result<Location> {
        let mut copy = File::open(&self.copy)?;
        self.home
            .backend
            .write(&self.remote, &mut copy, &mut |_| Ok(()))?;
        Ok(self.home)
    }

    pub fn name(&self) -> String {
        self.remote
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::fs::ftp::fake::FakeServer;
    use crate::testdir::TestDir;
    use std::sync::Arc;

    fn save(copy: &Path, content: &str, seconds: u64) {
        fs::write(copy, content).unwrap();
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + seconds);
        File::options()
            .write(true)
            .open(copy)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[test]
    fn a_saved_copy_goes_to_the_server_once_it_has_settled() {
        let server = FakeServer::start();
        let dir = TestDir::new();
        let copy = dir.path().join("notes.txt");
        save(&copy, "first", 0);
        let home = Location {
            backend: Arc::new(server.connect()),
            dir: "/".into(),
        };
        let mut edits = Edits::default();
        assert!(edits.is_empty());
        edits.watch(copy.clone(), home, "/notes.txt".into());
        assert!(edits.saved().is_empty(), "nothing was saved yet");

        save(&copy, "second", 5);
        assert!(edits.saved().is_empty(), "the editor may still be writing");
        let uploads = edits.saved();
        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0].name(), "notes.txt");
        for upload in uploads {
            upload.send().unwrap();
        }
        assert_eq!(
            fs::read_to_string(server.root().join("notes.txt")).unwrap(),
            "second"
        );
        assert!(edits.saved().is_empty(), "one save is one upload");
    }
}
