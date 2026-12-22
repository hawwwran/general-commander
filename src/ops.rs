//! Copying, moving and deleting what a pane has marked. A job runs off the UI thread and
//! tells a [`Tracker`] where it is; the window reads the tracker to draw the progress and
//! sets it to stop the job.
//!
//! A job stops at the first thing that fails and says what it was. What it did until then
//! stays done.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::fs::{Backend, Entry, Location};
use crate::scratch;

/// What happens to a file that is at the target already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    Overwrite,
    Skip,
}

#[derive(Debug, Clone)]
pub struct Transfer {
    pub from: Location,
    pub entries: Vec<Entry>,
    pub to: Location,
    pub existing: Existing,
}

#[derive(Debug, Clone)]
pub enum Job {
    Copy(Transfer),
    Move(Transfer),
    Delete {
        from: Location,
        entries: Vec<Entry>,
        /// To the trash, from where the user can get them back.
        trash: bool,
    },
}

impl Job {
    /// What the job did, for the line that reports it: "Copied: 3".
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Copy(_) => "Copied",
            Self::Move(_) => "Moved",
            Self::Delete { trash: true, .. } => "Moved to the trash",
            Self::Delete { trash: false, .. } => "Deleted",
        }
    }
}

impl Transfer {
    /// Why the transfer makes no sense, before anything is asked or touched.
    pub fn refusal(&self) -> Option<&'static str> {
        if !self.from.same_tree(&self.to) {
            return None;
        }
        let from = real(&self.from);
        let to = real(&self.to);
        if from == to {
            return Some("Both panes show the same folder");
        }
        let into_itself = self
            .entries
            .iter()
            .any(|entry| entry.is_dir && to.starts_with(from.join(&entry.name)));
        into_itself.then_some("A folder cannot go into itself")
    }
}

/// The directory with the links in its path followed, where it is on the local disk: two
/// spellings of one folder must not pass for two folders.
fn real(location: &Location) -> PathBuf {
    location
        .backend
        .local_path(&location.dir)
        .and_then(|dir| fs::canonicalize(dir).ok())
        .unwrap_or_else(|| location.dir.clone())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The path being worked on.
    pub current: String,
    pub done: u64,
    pub skipped: u64,
    pub bytes: u64,
    /// The bytes the job has to move, once [`measure`] has added them up.
    pub total: Option<u64>,
}

/// What a job the user stopped says in place of an error.
pub const CANCELLED: &str = "Cancelled";

#[derive(Debug, Default)]
pub struct Tracker {
    cancelled: AtomicBool,
    state: Mutex<State>,
}

impl Tracker {
    /// The job stops before the next file, or the next piece of the one it is copying.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn state(&self) -> State {
        self.locked().clone()
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn check(&self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err(io::Error::other(CANCELLED))
        } else {
            Ok(())
        }
    }

    fn on(&self, path: &Path) -> io::Result<()> {
        self.check()?;
        self.locked().current = path.display().to_string();
        Ok(())
    }

    fn moved(&self, bytes: u64) -> io::Result<()> {
        self.check()?;
        self.locked().bytes += bytes;
        Ok(())
    }

    fn count(&self) {
        self.locked().done += 1;
    }

    fn skip(&self) {
        self.locked().skipped += 1;
    }
}

/// Adds up what a copy or a move has to carry and tells the tracker, for a job whose
/// progress is shown as a part of the whole. It reads every folder the job will read
/// again, so it is for a job nobody waits in front of. Blocks.
pub fn measure(job: &Job, tracker: &Tracker) -> io::Result<()> {
    let (Job::Copy(transfer) | Job::Move(transfer)) = job else {
        return Ok(());
    };
    let total = size(
        &*transfer.from.backend,
        &transfer.from.dir,
        &transfer.entries,
        tracker,
    )?;
    tracker.locked().total = Some(total);
    Ok(())
}

/// A link counts for nothing: it goes over as a link, or its target's size is not known.
fn size(from: &dyn Backend, dir: &Path, entries: &[Entry], tracker: &Tracker) -> io::Result<u64> {
    let mut bytes = 0;
    for entry in entries.iter().filter(|entry| !entry.is_link) {
        if entry.is_dir {
            tracker.check()?;
            let inside = dir.join(&entry.name);
            bytes += size(from, &inside, &from.list(&inside)?, tracker)?;
        } else {
            bytes += entry.size;
        }
    }
    Ok(bytes)
}

/// Blocks until the job is through.
pub fn run(job: &Job, tracker: &Tracker) -> io::Result<()> {
    match job {
        Job::Copy(transfer) => Mover::new(transfer, tracker, false).all(transfer),
        Job::Move(transfer) => Mover::new(transfer, tracker, true).all(transfer),
        Job::Delete {
            from,
            entries,
            trash,
        } => delete(from, entries, *trash, tracker),
    }
}

struct Mover<'a> {
    from: &'a dyn Backend,
    to: &'a dyn Backend,
    same_tree: bool,
    existing: Existing,
    /// The source is removed once it is at the target.
    moving: bool,
    tracker: &'a Tracker,
}

impl<'a> Mover<'a> {
    fn new(transfer: &'a Transfer, tracker: &'a Tracker, moving: bool) -> Self {
        Self {
            from: &*transfer.from.backend,
            to: &*transfer.to.backend,
            same_tree: transfer.from.same_tree(&transfer.to),
            existing: transfer.existing,
            moving,
            tracker,
        }
    }

    fn all(&self, transfer: &Transfer) -> io::Result<()> {
        if let Some(why) = transfer.refusal() {
            return Err(io::Error::other(why));
        }
        self.entries(&transfer.from.dir, &transfer.entries, &transfer.to.dir)?;
        Ok(())
    }

    /// Whether everything went over. A directory that kept something back, because a
    /// file was skipped, is not removed when moving.
    fn entries(&self, from_dir: &Path, entries: &[Entry], to_dir: &Path) -> io::Result<bool> {
        let there: HashMap<OsString, Entry> = self
            .to
            .list(to_dir)?
            .into_iter()
            .map(|entry| (entry.name.clone(), entry))
            .collect();
        let mut all = true;
        for entry in entries {
            all &= self.entry(from_dir, entry, to_dir, there.get(&entry.name))?;
        }
        Ok(all)
    }

    fn entry(
        &self,
        from_dir: &Path,
        entry: &Entry,
        to_dir: &Path,
        there: Option<&Entry>,
    ) -> io::Result<bool> {
        let source = from_dir.join(&entry.name);
        let target = to_dir.join(&entry.name);
        self.tracker.on(&source)?;
        // Within one tree a rename moves a whole directory at once. Where it cannot, as
        // across two disks, the content is copied and the source removed.
        if self.moving
            && self.same_tree
            && there.is_none()
            && self.from.rename(&source, &target).is_ok()
        {
            self.tracker.count();
            return Ok(true);
        }
        if entry.is_link {
            self.link(entry, &source, &target, there)
        } else if entry.is_dir {
            self.dir(&source, &target, there)
        } else {
            self.file(&source, &target, there)
        }
    }

    fn dir(&self, source: &Path, target: &Path, there: Option<&Entry>) -> io::Result<bool> {
        match there {
            Some(there) if !there.is_dir => return Err(in_the_way(target, "a file")),
            Some(_) => {}
            None => self.to.make_dir(target)?,
        }
        let children = self.from.list(source)?;
        let all = self.entries(source, &children, target)?;
        if all && self.moving {
            self.from.remove_dir(source)?;
        }
        Ok(all)
    }

    fn file(&self, source: &Path, target: &Path, there: Option<&Entry>) -> io::Result<bool> {
        match there {
            Some(there) if there.is_dir => return Err(in_the_way(target, "a folder")),
            Some(_) if self.existing == Existing::Skip => {
                self.tracker.skip();
                return Ok(false);
            }
            _ => {}
        }
        self.content(source, target, there.is_none())?;
        if self.moving {
            self.from.remove_file(source)?;
        }
        self.tracker.count();
        Ok(true)
    }

    /// A link stays a link on the local disk. Elsewhere there are no links to make: one
    /// to a file goes over as the file, and one to a folder stays behind, as following
    /// it could go round in circles.
    fn link(
        &self,
        entry: &Entry,
        source: &Path,
        target: &Path,
        there: Option<&Entry>,
    ) -> io::Result<bool> {
        let (Some(local_source), Some(local_target)) =
            (self.from.local_path(source), self.to.local_path(target))
        else {
            if entry.is_dir {
                self.tracker.skip();
                return Ok(false);
            }
            return self.file(source, target, there);
        };
        match there {
            Some(there) if there.is_dir && !there.is_link => {
                return Err(in_the_way(target, "a folder"));
            }
            Some(_) if self.existing == Existing::Skip => {
                self.tracker.skip();
                return Ok(false);
            }
            Some(_) => fs::remove_file(&local_target)?,
            None => {}
        }
        std::os::unix::fs::symlink(fs::read_link(&local_source)?, &local_target)?;
        if self.moving {
            self.from.remove_file(source)?;
        }
        self.tracker.count();
        Ok(true)
    }

    /// `fresh`: nothing was at the target, so what a failed copy leaves there is removed.
    /// A file being overwritten is left as far as the copy got, like `cp` leaves it.
    fn content(&self, source: &Path, target: &Path, fresh: bool) -> io::Result<()> {
        let mut moved = |bytes| self.tracker.moved(bytes);
        match (self.from.local_path(source), self.to.local_path(target)) {
            (Some(local_source), local_target) => {
                if let Some(local_target) = &local_target
                    && same_file(&local_source, local_target)
                {
                    // Opening it for writing would empty the file being read.
                    return Err(io::Error::other(format!(
                        "{} would be copied onto itself",
                        source.display()
                    )));
                }
                let mut file = File::open(&local_source)?;
                let written = self.to.write(target, &mut file, &mut moved);
                if written.is_err() && fresh {
                    let _ = self.to.remove_file(target);
                }
                written?;
                if let Some(local_target) = local_target {
                    carry_attributes(&local_source, &local_target);
                }
                Ok(())
            }
            (None, Some(local_target)) => {
                let mut file = File::create(&local_target)?;
                let read = self.from.read(source, &mut file, &mut moved);
                drop(file);
                if read.is_err() && fresh {
                    let _ = fs::remove_file(&local_target);
                }
                read
            }
            // From server to server by way of the local disk: a server sends a file to
            // this side only.
            (None, None) => {
                let held = scratch::file(source.file_name().unwrap_or_default())?;
                let copied = fetch(self.from, source, &held, self.tracker)
                    .and_then(|()| File::open(&held))
                    .and_then(|mut file| self.to.write(target, &mut file, &mut moved));
                scratch::discard(&held);
                if copied.is_err() && fresh {
                    let _ = self.to.remove_file(target);
                }
                copied
            }
        }
    }
}

/// Copies a file of a backend to `to` on the local disk, which blocks.
pub fn fetch(from: &dyn Backend, path: &Path, to: &Path, tracker: &Tracker) -> io::Result<()> {
    tracker.on(path)?;
    let mut file = File::create(to)?;
    from.read(path, &mut file, &mut |bytes| tracker.moved(bytes))
}

fn in_the_way(target: &Path, what: &str) -> io::Error {
    io::Error::other(format!("{what} is in the way at {}", target.display()))
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The time and the permissions of a copy are the original's, where the target's file
/// system keeps them.
fn carry_attributes(source: &Path, target: &Path) {
    let Ok(metadata) = fs::metadata(source) else {
        return;
    };
    // The time first: a read-only original would make the copy read-only before it.
    if let (Ok(modified), Ok(file)) = (
        metadata.modified(),
        File::options().write(true).open(target),
    ) {
        let _ = file.set_modified(modified);
    }
    let _ = fs::set_permissions(target, metadata.permissions());
}

fn delete(from: &Location, entries: &[Entry], trash: bool, tracker: &Tracker) -> io::Result<()> {
    let backend = &*from.backend;
    if trash {
        let paths: Vec<PathBuf> = entries
            .iter()
            .map(|entry| from.dir.join(&entry.name))
            .collect();
        if let Some(first) = paths.first() {
            tracker.on(first)?;
        }
        backend.trash(&paths)?;
        for _ in &paths {
            tracker.count();
        }
        return Ok(());
    }
    for entry in entries {
        remove(backend, &from.dir.join(&entry.name), entry, tracker)?;
    }
    Ok(())
}

fn remove(backend: &dyn Backend, path: &Path, entry: &Entry, tracker: &Tracker) -> io::Result<()> {
    tracker.on(path)?;
    // A link to a directory is removed as the link: what it points to is not this
    // directory's to delete.
    if entry.is_dir && !entry.is_link {
        for child in backend.list(path)? {
            remove(backend, &path.join(&child.name), &child, tracker)?;
        }
        backend.remove_dir(path)?;
    } else {
        backend.remove_file(path)?;
    }
    tracker.count();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::Arc;

    use super::*;
    use crate::fs::Progress;
    use crate::fs::ftp::fake::FakeServer;
    use crate::fs::local::Local;
    use crate::testdir::TestDir;

    /// The local disk under another label, so that a transfer takes it for another tree,
    /// as it takes a server.
    #[derive(Debug)]
    struct Elsewhere;

    impl Backend for Elsewhere {
        fn label(&self) -> String {
            "elsewhere:".into()
        }
        fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
            Local.list(dir)
        }
        fn local_path(&self, _: &Path) -> Option<PathBuf> {
            None
        }
        fn read(&self, path: &Path, sink: &mut dyn Write, progress: Progress) -> io::Result<()> {
            Local.read(path, sink, progress)
        }
        fn write(&self, path: &Path, source: &mut dyn Read, progress: Progress) -> io::Result<()> {
            Local.write(path, source, progress)
        }
        fn has_file(&self, path: &Path) -> io::Result<bool> {
            Local.has_file(path)
        }
        fn make_dir(&self, path: &Path) -> io::Result<()> {
            Local.make_dir(path)
        }
        fn remove_file(&self, path: &Path) -> io::Result<()> {
            Local.remove_file(path)
        }
        fn remove_dir(&self, path: &Path) -> io::Result<()> {
            Local.remove_dir(path)
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            Local.rename(from, to)
        }
    }

    fn local(path: &Path) -> Location {
        Location::local(path.to_owned())
    }

    fn elsewhere(path: &Path) -> Location {
        Location {
            backend: Arc::new(Elsewhere),
            dir: path.to_owned(),
        }
    }

    /// Everything in `from`, as a pane with all of it selected would hand it over.
    fn transfer(from: Location, to: Location, existing: Existing) -> Transfer {
        let entries = from.backend.list(&from.dir).unwrap();
        Transfer {
            from,
            entries,
            to,
            existing,
        }
    }

    /// `a.txt`, `sub/b.txt` and `sub/deep/c.txt`.
    fn tree(dir: &Path) {
        fs::create_dir_all(dir.join("sub/deep")).unwrap();
        fs::write(dir.join("a.txt"), b"alpha").unwrap();
        fs::write(dir.join("sub/b.txt"), b"beta").unwrap();
        fs::write(dir.join("sub/deep/c.txt"), b"gamma").unwrap();
    }

    fn text(path: PathBuf) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn a_tree_goes_to_an_ftp_server_and_comes_back() {
        let (from, back) = (TestDir::new(), TestDir::new());
        tree(from.path());
        let server = FakeServer::start();
        let there = Location {
            backend: Arc::new(server.connect()),
            dir: "/".into(),
        };

        let tracker = Tracker::default();
        let up = Job::Copy(transfer(local(from.path()), there.clone(), Existing::Skip));
        run(&up, &tracker).unwrap();
        assert_eq!(text(server.root().join("sub/deep/c.txt")), "gamma");
        assert_eq!(tracker.state().done, 3);

        let down = Job::Move(transfer(there.clone(), local(back.path()), Existing::Skip));
        run(&down, &Tracker::default()).unwrap();
        assert_eq!(text(back.path().join("a.txt")), "alpha");
        assert_eq!(text(back.path().join("sub/b.txt")), "beta");
        assert!(there.backend.list(&there.dir).unwrap().is_empty());
    }

    #[test]
    fn a_copy_is_measured_as_the_bytes_it_then_moves() {
        let (from, to) = (TestDir::new(), TestDir::new());
        fs::create_dir_all(from.path().join("sub/deep")).unwrap();
        fs::write(from.path().join("a.txt"), "alpha").unwrap();
        fs::write(from.path().join("sub/b.txt"), "be").unwrap();
        fs::write(from.path().join("sub/deep/c.txt"), "gamma, longer").unwrap();
        symlink("a.txt", from.path().join("link")).unwrap();

        let tracker = Tracker::default();
        let job = Job::Copy(transfer(
            local(from.path()),
            local(to.path()),
            Existing::Skip,
        ));
        assert_eq!(tracker.state().total, None);
        measure(&job, &tracker).unwrap();
        assert_eq!(tracker.state().total, Some(20));
        run(&job, &tracker).unwrap();
        assert_eq!(tracker.state().bytes, 20);

        let stopped = Tracker::default();
        stopped.cancel();
        assert!(measure(&job, &stopped).is_err());
        assert_eq!(stopped.state().total, None);
    }

    #[test]
    fn a_tree_goes_from_one_server_to_another() {
        let (one, other) = (FakeServer::start(), FakeServer::start());
        tree(one.root());
        let at = |server: &FakeServer| Location {
            backend: Arc::new(server.connect()),
            dir: "/".into(),
        };
        let tracker = Tracker::default();
        let job = Job::Copy(transfer(at(&one), at(&other), Existing::Skip));
        run(&job, &tracker).unwrap();
        assert_eq!(text(other.root().join("a.txt")), "alpha");
        assert_eq!(text(other.root().join("sub/deep/c.txt")), "gamma");
        assert_eq!(text(one.root().join("a.txt")), "alpha");
        assert_eq!(tracker.state().done, 3);
    }

    #[test]
    fn a_copy_takes_the_whole_tree_and_leaves_the_source() {
        let (from, to) = (TestDir::new(), TestDir::new());
        tree(from.path());
        fs::set_permissions(from.path().join("a.txt"), fs::Permissions::from_mode(0o600)).unwrap();

        let tracker = Tracker::default();
        let job = Job::Copy(transfer(
            local(from.path()),
            local(to.path()),
            Existing::Skip,
        ));
        run(&job, &tracker).unwrap();

        assert_eq!(text(to.path().join("a.txt")), "alpha");
        assert_eq!(text(to.path().join("sub/deep/c.txt")), "gamma");
        assert_eq!(text(from.path().join("sub/b.txt")), "beta");
        let mode = fs::metadata(to.path().join("a.txt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let state = tracker.state();
        assert_eq!((state.done, state.skipped, state.bytes), (3, 0, 14));
    }

    #[test]
    fn what_is_there_already_is_skipped_or_overwritten_as_asked() {
        let (from, to) = (TestDir::new(), TestDir::new());
        tree(from.path());
        fs::create_dir(to.path().join("sub")).unwrap();
        fs::write(to.path().join("a.txt"), b"old").unwrap();
        fs::write(to.path().join("sub/b.txt"), b"old").unwrap();

        let tracker = Tracker::default();
        let skip = transfer(local(from.path()), local(to.path()), Existing::Skip);
        run(&Job::Copy(skip), &tracker).unwrap();
        assert_eq!(text(to.path().join("a.txt")), "old");
        assert_eq!(text(to.path().join("sub/b.txt")), "old");
        assert_eq!(text(to.path().join("sub/deep/c.txt")), "gamma");
        assert_eq!((tracker.state().done, tracker.state().skipped), (1, 2));

        let overwrite = transfer(local(from.path()), local(to.path()), Existing::Overwrite);
        run(&Job::Copy(overwrite), &Tracker::default()).unwrap();
        assert_eq!(text(to.path().join("a.txt")), "alpha");
        assert_eq!(text(to.path().join("sub/b.txt")), "beta");
    }

    #[test]
    fn a_move_within_a_tree_renames() {
        let (from, to) = (TestDir::new(), TestDir::new());
        tree(from.path());
        let tracker = Tracker::default();
        let job = Job::Move(transfer(
            local(from.path()),
            local(to.path()),
            Existing::Skip,
        ));
        run(&job, &tracker).unwrap();
        assert_eq!(text(to.path().join("sub/deep/c.txt")), "gamma");
        assert_eq!(fs::read_dir(from.path()).unwrap().count(), 0);
        // `a.txt` and `sub`, each in one rename.
        assert_eq!(tracker.state().done, 2);
    }

    #[test]
    fn a_move_to_another_tree_copies_and_keeps_what_was_skipped() {
        let (from, to) = (TestDir::new(), TestDir::new());
        tree(from.path());
        fs::create_dir(to.path().join("sub")).unwrap();
        fs::write(to.path().join("sub/b.txt"), b"old").unwrap();

        let job = Job::Move(transfer(
            local(from.path()),
            elsewhere(to.path()),
            Existing::Skip,
        ));
        run(&job, &Tracker::default()).unwrap();

        assert_eq!(text(to.path().join("a.txt")), "alpha");
        assert_eq!(text(to.path().join("sub/b.txt")), "old");
        assert_eq!(text(to.path().join("sub/deep/c.txt")), "gamma");
        assert!(!from.path().join("a.txt").exists());
        assert!(!from.path().join("sub/deep").exists());
        assert_eq!(text(from.path().join("sub/b.txt")), "beta");
    }

    #[test]
    fn a_copy_from_another_tree_reads_through_the_backend() {
        let (from, to) = (TestDir::new(), TestDir::new());
        tree(from.path());
        let job = Job::Copy(transfer(
            elsewhere(from.path()),
            local(to.path()),
            Existing::Skip,
        ));
        run(&job, &Tracker::default()).unwrap();
        assert_eq!(text(to.path().join("sub/deep/c.txt")), "gamma");
    }

    #[test]
    fn a_link_is_copied_as_a_link_and_deleted_as_one() {
        let (from, to, outside) = (TestDir::new(), TestDir::new(), TestDir::new());
        fs::write(outside.path().join("kept.txt"), b"kept").unwrap();
        symlink(outside.path(), from.path().join("link")).unwrap();

        let copy = transfer(local(from.path()), local(to.path()), Existing::Skip);
        run(&Job::Copy(copy), &Tracker::default()).unwrap();
        let copied = to.path().join("link");
        assert!(fs::symlink_metadata(&copied).unwrap().is_symlink());
        assert_eq!(fs::read_link(&copied).unwrap(), outside.path());

        let delete = Job::Delete {
            entries: Local.list(to.path()).unwrap(),
            from: local(to.path()),
            trash: false,
        };
        run(&delete, &Tracker::default()).unwrap();
        assert!(fs::symlink_metadata(&copied).is_err());
        assert_eq!(text(outside.path().join("kept.txt")), "kept");
    }

    #[test]
    fn a_link_to_a_folder_stays_behind_where_there_are_no_links() {
        let (from, to, outside) = (TestDir::new(), TestDir::new(), TestDir::new());
        symlink(outside.path(), from.path().join("link")).unwrap();
        let tracker = Tracker::default();
        let copy = transfer(local(from.path()), elsewhere(to.path()), Existing::Skip);
        run(&Job::Copy(copy), &tracker).unwrap();
        assert_eq!(fs::read_dir(to.path()).unwrap().count(), 0);
        assert_eq!(tracker.state().skipped, 1);
    }

    #[test]
    fn deleting_for_good_removes_the_tree() {
        let dir = TestDir::new();
        tree(dir.path());
        let tracker = Tracker::default();
        let job = Job::Delete {
            entries: Local.list(dir.path()).unwrap(),
            from: local(dir.path()),
            trash: false,
        };
        run(&job, &tracker).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        // Three files and two directories.
        assert_eq!(tracker.state().done, 5);
    }

    #[test]
    fn a_transfer_onto_itself_is_refused() {
        let dir = TestDir::new();
        tree(dir.path());
        symlink(dir.path(), dir.path().join("alias")).unwrap();

        let same = transfer(local(dir.path()), local(dir.path()), Existing::Overwrite);
        assert_eq!(same.refusal(), Some("Both panes show the same folder"));
        let alias = transfer(
            local(dir.path()),
            local(&dir.path().join("alias")),
            Existing::Overwrite,
        );
        assert_eq!(alias.refusal(), Some("Both panes show the same folder"));
        assert!(run(&Job::Copy(alias), &Tracker::default()).is_err());
        assert_eq!(text(dir.path().join("a.txt")), "alpha");

        let inside = transfer(
            local(dir.path()),
            local(&dir.path().join("sub/deep")),
            Existing::Skip,
        );
        assert_eq!(inside.refusal(), Some("A folder cannot go into itself"));
    }

    #[test]
    fn a_cancelled_job_stops_and_says_so() {
        let (from, to) = (TestDir::new(), TestDir::new());
        tree(from.path());
        let tracker = Tracker::default();
        tracker.cancel();
        let job = Job::Copy(transfer(
            local(from.path()),
            local(to.path()),
            Existing::Skip,
        ));
        let err = run(&job, &tracker).unwrap_err();
        assert_eq!(err.to_string(), "Cancelled");
        assert_eq!(fs::read_dir(to.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_folder_does_not_replace_a_file_of_its_name() {
        let (from, to) = (TestDir::new(), TestDir::new());
        tree(from.path());
        fs::write(to.path().join("sub"), b"a file").unwrap();
        let job = Job::Copy(transfer(
            local(from.path()),
            local(to.path()),
            Existing::Overwrite,
        ));
        let err = run(&job, &Tracker::default()).unwrap_err();
        assert!(err.to_string().starts_with("a file is in the way"));
        assert_eq!(text(to.path().join("sub")), "a file");
    }
}
