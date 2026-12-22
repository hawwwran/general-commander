//! Copying, moving and deleting what a pane has marked. A job runs off the UI thread and
//! tells a [`Tracker`] where it is; the window reads the tracker to draw the progress and
//! sets it to stop the job.
//!
//! A job stops at the first thing that fails and says what it was. What it did until then
//! stays done.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::fs::{Backend, Entry, Location};
use crate::scratch;

/// What happens to a file that is at the target already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    Overwrite,
    Skip,
    /// Overwritten where the file that comes is the newer one, left alone otherwise,
    /// also where one of the two times is not known.
    Older,
    /// Both are kept: the file that comes gets a name that is free, as `name (2).txt`.
    Rename,
    /// The user is asked at each: see [`Tracker::answer`].
    Ask,
    /// Overwritten where the file at the target is behind the one that comes, as
    /// [`compare`] counts it: for bringing a folder up to date.
    Outdated,
}

/// How a folder and all below it stands against another, file by file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comparison {
    /// Not at the target.
    pub new: u64,
    /// At the target, but behind: older, or of another size and not newer.
    pub outdated: u64,
    pub same: u64,
    /// Of another size at the target and newer there: changed there, and left alone.
    pub newer_there: u64,
    /// At the top of the target and not here: left alone, and not looked into.
    pub only_there: u64,
    /// What bringing the target up to date has to carry.
    pub bytes: u64,
}

impl Comparison {
    /// How many files bringing the target up to date sends.
    pub fn to_send(&self) -> u64 {
        self.new + self.outdated
    }
}

/// Whether the file at the target is behind the one that comes: the one that comes is
/// newer, or the sizes differ and the one at the target is not the newer one. Where a
/// time is not known, only the size tells.
fn is_behind(coming: &Entry, there: &Entry) -> bool {
    match (coming.modified, there.modified) {
        (Some(coming_at), Some(there_at)) if coming_at > there_at => true,
        (Some(coming_at), Some(there_at)) if coming_at < there_at => false,
        _ => coming.size != there.size,
    }
}

/// Compares what is in `from` with what is in `to`, all the way down. Blocks.
pub fn compare(from: &Location, to: &Location) -> io::Result<(Comparison, Vec<Entry>)> {
    let mut comparison = Comparison::default();
    let entries = from.backend.list(&from.dir)?;
    let there = to.backend.list(&to.dir)?;
    let here: Names = by_name(entries.clone());
    comparison.only_there = there
        .iter()
        .filter(|entry| !here.contains_key(&entry.name))
        .count() as u64;
    compare_in(from, &entries, Some((to, there)), &mut comparison)?;
    Ok((comparison, entries))
}

/// `there` is None below a folder the target does not have: all in it is new.
fn compare_in(
    from: &Location,
    entries: &[Entry],
    there: Option<(&Location, Vec<Entry>)>,
    comparison: &mut Comparison,
) -> io::Result<()> {
    let (to, there) = match there {
        Some((to, there)) => (Some(to), by_name(there)),
        None => (None, Names::new()),
    };
    // A link is left out, as the measuring of a copy leaves it out: it goes over as a
    // link, or not at all.
    for entry in entries.iter().filter(|entry| !entry.is_link) {
        let found = there.get(&entry.name);
        if entry.is_dir {
            let inside = from.child(&entry.name);
            let children = inside.backend.list(&inside.dir)?;
            let below = match (to, found) {
                (Some(to), Some(found)) if found.is_dir => {
                    let to = to.child(&entry.name);
                    let listed = to.backend.list(&to.dir)?;
                    Some((to, listed))
                }
                _ => None,
            };
            let below = below.as_ref().map(|(to, listed)| (to, listed.clone()));
            compare_in(&inside, &children, below, comparison)?;
        } else {
            match found {
                None => {
                    comparison.new += 1;
                    comparison.bytes += entry.size;
                }
                Some(found) if !found.is_dir && is_behind(entry, found) => {
                    comparison.outdated += 1;
                    comparison.bytes += entry.size;
                }
                // Newer and of the same size is what a copy made earlier looks like.
                Some(found)
                    if !found.is_dir
                        && found.size != entry.size
                        && matches!(
                            (found.modified, entry.modified),
                            (Some(there_at), Some(coming_at)) if there_at > coming_at
                        ) =>
                {
                    comparison.newer_there += 1;
                }
                Some(_) => comparison.same += 1,
            }
        }
    }
    Ok(())
}

fn by_name(entries: Vec<Entry>) -> Names {
    entries
        .into_iter()
        .map(|entry| (entry.name.clone(), entry))
        .collect()
}

/// A file that comes and the one of its name that is at the target, for the user to
/// say what to do. Each with its size and when it was changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clash {
    pub target: String,
    pub coming: (u64, Option<SystemTime>),
    pub there: (u64, Option<SystemTime>),
}

#[derive(Debug, Clone, Copy)]
struct Answer {
    existing: Existing,
    for_rest: bool,
}

#[derive(Debug, Clone)]
pub struct Transfer {
    pub from: Location,
    pub entries: Vec<Entry>,
    pub to: Location,
    pub existing: Existing,
    /// The transfer was begun before and stopped. A file at the target that has the
    /// size of the one that comes and is not older went over then, and is not sent
    /// again, whatever `existing` says.
    pub resume: bool,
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
    /// The job to run in place of this one after it stopped half way, where going on
    /// from there makes sense: for a copy or a move. Deleting begins again as it is.
    pub fn resumed(mut self) -> Self {
        if let Self::Copy(transfer) | Self::Move(transfer) = &mut self {
            transfer.resume = true;
        }
        self
    }

    /// The job through connections of its own, for one that is to go on beside what
    /// the panes ask for.
    pub fn apart(self) -> Self {
        let apart = |transfer: Transfer| Transfer {
            from: transfer.from.apart(),
            to: transfer.to.apart(),
            ..transfer
        };
        match self {
            Self::Copy(transfer) => Self::Copy(apart(transfer)),
            Self::Move(transfer) => Self::Move(apart(transfer)),
            Self::Delete {
                from,
                entries,
                trash,
            } => Self::Delete {
                from: from.apart(),
                entries,
                trash,
            },
        }
    }

    /// What the job does, to go before what it does it to: "Copy 3 items".
    pub fn name(&self) -> &'static str {
        match self {
            Self::Copy(_) => "Copy",
            Self::Move(_) => "Move",
            Self::Delete { trash: true, .. } => "Move to the trash:",
            Self::Delete { trash: false, .. } => "Delete",
        }
    }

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
        // The archive's file must not be taken away from under what goes into it.
        if let Some((holder, name)) = self.to.backend.outside()
            && self.from.same_tree(&holder)
        {
            let (from, archive) = (real(&self.from), real(&holder).join(name));
            let holds = |entry: &Entry| archive.starts_with(from.join(&entry.name));
            if self.entries.iter().any(holds) {
                return Some("An archive cannot go into itself");
            }
        }
        if !self.from.same_tree(&self.to) {
            return None;
        }
        let from = real(&self.from);
        let to = real(&self.to);
        if from == to {
            return Some("It is in that folder already");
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
    /// What the job waits for the user to decide, while it does.
    pub asking: Option<Clash>,
}

/// How often a job that asked looks for the answer.
const ASK_POLL: Duration = Duration::from_millis(30);

/// What a job the user stopped says in place of an error.
pub const CANCELLED: &str = "Cancelled";

#[derive(Debug, Default)]
pub struct Tracker {
    cancelled: AtomicBool,
    state: Mutex<State>,
    answer: Mutex<Option<Answer>>,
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

    /// What to do with the file the job asks about: `existing` is not `Ask`. With
    /// `for_rest` the job does the same at every file that follows and asks no more.
    pub fn answer(&self, existing: Existing, for_rest: bool) {
        if self.locked().asking.take().is_some() {
            let answer = Answer { existing, for_rest };
            *self.answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(answer);
        }
    }

    /// Waits for [`Tracker::answer`], or for the job to be cancelled.
    fn ask(&self, clash: Clash) -> io::Result<Answer> {
        self.locked().asking = Some(clash);
        loop {
            if let Err(cancelled) = self.check() {
                self.locked().asking = None;
                return Err(cancelled);
            }
            let answer = self
                .answer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(answer) = answer {
                return Ok(answer);
            }
            thread::sleep(ASK_POLL);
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
    let (from, to) = match job {
        Job::Copy(transfer) | Job::Move(transfer) => (&transfer.from, Some(&transfer.to)),
        Job::Delete { from, .. } => (from, None),
    };
    // An archive is written anew once for all the job does, and also for what a
    // job that failed or was stopped did until then.
    from.backend.hold();
    let held = to.is_some_and(|to| to.backend.hold());
    let mut moved = Vec::new();
    let done = match job {
        Job::Copy(transfer) => Mover::new(transfer, tracker, false).all(transfer),
        Job::Move(transfer) => {
            let mut mover = Mover::new(transfer, tracker, true);
            mover.moved = held.then(RefCell::default);
            let done = mover.all(transfer);
            moved = mover.moved.take().unwrap_or_default().into_inner();
            done
        }
        Job::Delete {
            from,
            entries,
            trash,
        } => delete(from, entries, *trash, tracker),
    };
    let to_settled = to.map_or(Ok(()), |to| to.backend.settle());
    // What a move took to a target that held it back leaves its source only now,
    // when the target has it for good.
    let removed = match &to_settled {
        Ok(()) => moved.iter().try_for_each(|(source, is_dir)| match is_dir {
            true => from.backend.remove_dir(source),
            false => from.backend.remove_file(source),
        }),
        Err(_) => Ok(()),
    };
    let from_settled = from.backend.settle();
    done.and(to_settled).and(removed).and(from_settled)
}

struct Mover<'a> {
    from: &'a dyn Backend,
    to: &'a dyn Backend,
    same_tree: bool,
    resume: bool,
    /// In a cell, as an answer "for the rest" changes it while the job runs.
    existing: Cell<Existing>,
    /// The source is removed once it is at the target.
    moving: bool,
    /// What is at a target that holds its changes back, to remove at the source
    /// when they are kept: paths, and whether each is a directory. None where the
    /// source is removed as soon as its copy is made.
    moved: Option<RefCell<Vec<(PathBuf, bool)>>>,
    tracker: &'a Tracker,
}

impl<'a> Mover<'a> {
    fn new(transfer: &'a Transfer, tracker: &'a Tracker, moving: bool) -> Self {
        Self {
            from: &*transfer.from.backend,
            to: &*transfer.to.backend,
            same_tree: transfer.from.same_tree(&transfer.to),
            resume: transfer.resume,
            existing: Cell::new(transfer.existing),
            moving,
            moved: None,
            tracker,
        }
    }

    /// Removes what was moved from its source, now or when the target keeps it.
    fn leave(&self, source: &Path, is_dir: bool) -> io::Result<()> {
        match (&self.moved, is_dir) {
            (Some(moved), _) => {
                moved.borrow_mut().push((source.to_owned(), is_dir));
                Ok(())
            }
            (None, true) => self.from.remove_dir(source),
            (None, false) => self.from.remove_file(source),
        }
    }

    fn all(&self, transfer: &Transfer) -> io::Result<()> {
        if let Some(why) = transfer.refusal() {
            return Err(io::Error::other(why));
        }
        if self.resume && self.moving {
            // What the first run moved is no longer at the source, and is not asked
            // for again. Below the top the folders are read anew as it is.
            let left: Names = self
                .from
                .list(&transfer.from.dir)?
                .into_iter()
                .map(|entry| (entry.name.clone(), entry))
                .collect();
            let entries: Vec<Entry> = transfer
                .entries
                .iter()
                .filter(|entry| left.contains_key(&entry.name))
                .cloned()
                .collect();
            self.entries(&transfer.from.dir, &entries, &transfer.to.dir)?;
        } else {
            self.entries(&transfer.from.dir, &transfer.entries, &transfer.to.dir)?;
        }
        Ok(())
    }

    /// Whether everything went over. A directory that kept something back, because a
    /// file was skipped, is not removed when moving.
    fn entries(&self, from_dir: &Path, entries: &[Entry], to_dir: &Path) -> io::Result<bool> {
        let mut there: Names = self
            .to
            .list(to_dir)?
            .into_iter()
            .map(|entry| (entry.name.clone(), entry))
            .collect();
        let mut all = true;
        for entry in entries {
            all &= self.entry(from_dir, entry, to_dir, &mut there)?;
            // Whatever is at the target under this name now, the name is taken: a file
            // that is kept beside its namesake must not get it.
            there
                .entry(entry.name.clone())
                .or_insert_with(|| entry.clone());
        }
        Ok(all)
    }

    /// Where the file goes that has a namesake at the target, or None to leave it
    /// behind. A new name is noted in `taken`, so that the next file does not get it.
    fn place(
        &self,
        entry: &Entry,
        to_dir: &Path,
        there: &Entry,
        taken: &mut Names,
    ) -> io::Result<Option<Place>> {
        let target = to_dir.join(&entry.name);
        let newer = matches!(
            (entry.modified, there.modified),
            (Some(coming), Some(there)) if coming > there
        );
        if self.resume && entry.size == there.size && !newer && !entry.is_link {
            return Ok(None);
        }
        let mut existing = self.existing.get();
        if existing == Existing::Ask {
            let answer = self.tracker.ask(Clash {
                target: target.display().to_string(),
                coming: (entry.size, entry.modified),
                there: (there.size, there.modified),
            })?;
            if answer.for_rest {
                self.existing.set(answer.existing);
            }
            existing = answer.existing;
        }
        Ok(match existing {
            Existing::Overwrite => Some(Place::Over(target)),
            Existing::Older if newer => Some(Place::Over(target)),
            Existing::Rename => {
                let name = free_name(&entry.name, taken);
                taken.insert(name.clone(), entry.clone());
                Some(Place::Fresh(to_dir.join(name)))
            }
            Existing::Outdated if is_behind(entry, there) => Some(Place::Over(target)),
            Existing::Older | Existing::Skip | Existing::Ask | Existing::Outdated => None,
        })
    }

    fn entry(
        &self,
        from_dir: &Path,
        entry: &Entry,
        to_dir: &Path,
        taken: &mut Names,
    ) -> io::Result<bool> {
        let source = from_dir.join(&entry.name);
        let target = to_dir.join(&entry.name);
        let there = taken.get(&entry.name).cloned();
        let there = there.as_ref();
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
            self.link(entry, &source, to_dir, there, taken)
        } else if entry.is_dir {
            self.dir(&source, &target, there)
        } else {
            self.file(entry, &source, to_dir, there, taken)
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
            self.leave(source, true)?;
        }
        Ok(all)
    }

    fn file(
        &self,
        entry: &Entry,
        source: &Path,
        to_dir: &Path,
        there: Option<&Entry>,
        taken: &mut Names,
    ) -> io::Result<bool> {
        let place = match there {
            Some(there) if there.is_dir => {
                return Err(in_the_way(&to_dir.join(&entry.name), "a folder"));
            }
            Some(there) => self.place(entry, to_dir, there, taken)?,
            None => Some(Place::Fresh(to_dir.join(&entry.name))),
        };
        let Some(place) = place else {
            self.tracker.skip();
            return Ok(false);
        };
        let (target, fresh) = match &place {
            Place::Fresh(target) => (target, true),
            Place::Over(target) => (target, false),
        };
        // What comes from an archive or a server replaces a link that is in its place,
        // and is not written to where the link leads: the link may have come out of
        // an archive too, and lead anywhere.
        if !fresh
            && there.is_some_and(|there| there.is_link)
            && self.from.local_path(source).is_none()
            && let Some(local_target) = self.to.local_path(target)
        {
            fs::remove_file(local_target)?;
        }
        self.content(source, target, fresh)?;
        match self.to.local_path(target) {
            Some(local_target) if self.from.keeps_attributes() => {
                dress(&local_target, entry.modified, entry.mode);
            }
            Some(_) => {}
            None => self.to.set_attributes(target, entry.modified, entry.mode)?,
        }
        if self.moving {
            self.leave(source, false)?;
        }
        self.tracker.count();
        Ok(true)
    }

    /// A link stays a link on the local disk, also one that comes out of an archive.
    /// Elsewhere there are no links to make: one to a file goes over as the file, and
    /// one to a folder stays behind, as following it could go round in circles. So
    /// does one out of an archive, which has no file to send in its place.
    fn link(
        &self,
        entry: &Entry,
        source: &Path,
        to_dir: &Path,
        there: Option<&Entry>,
        taken: &mut Names,
    ) -> io::Result<bool> {
        let target = to_dir.join(&entry.name);
        let local_source = self.from.local_path(source);
        let told = match &local_source {
            Some(_) => None,
            None => self.from.link_target(source)?,
        };
        let to_local = self.to.local_path(&target).is_some();
        let points_to = match (local_source, told) {
            (Some(local_source), _) if to_local => fs::read_link(local_source)?,
            (None, Some(told)) if to_local => told,
            (None, Some(_)) => {
                self.tracker.skip();
                return Ok(false);
            }
            _ if entry.is_dir => {
                self.tracker.skip();
                return Ok(false);
            }
            _ => return self.file(entry, source, to_dir, there, taken),
        };
        let place = match there {
            Some(there) if there.is_dir && !there.is_link => {
                return Err(in_the_way(&target, "a folder"));
            }
            Some(there) => self.place(entry, to_dir, there, taken)?,
            None => Some(Place::Fresh(target)),
        };
        let local = |target: &Path| {
            let local = self.to.local_path(target);
            local.ok_or_else(|| io::Error::other("The target is not on the local disk"))
        };
        let local_target = match place {
            None => {
                self.tracker.skip();
                return Ok(false);
            }
            Some(Place::Fresh(target)) => local(&target)?,
            Some(Place::Over(target)) => {
                let local_target = local(&target)?;
                fs::remove_file(&local_target)?;
                local_target
            }
        };
        std::os::unix::fs::symlink(points_to, &local_target)?;
        if self.moving {
            self.leave(source, false)?;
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

/// The entries of a target directory by their names.
type Names = HashMap<OsString, Entry>;

/// Where a file is written.
enum Place {
    /// Nothing is there.
    Fresh(PathBuf),
    /// Onto the file that is there.
    Over(PathBuf),
}

/// `name (2).txt` for `name.txt`, with the first number that makes a name not taken.
fn free_name(name: &OsStr, taken: &Names) -> OsString {
    let whole = Path::new(name);
    let stem = whole.file_stem().unwrap_or(name);
    (2u32..)
        .map(|number| {
            let mut free = stem.to_owned();
            free.push(format!(" ({number})"));
            if let Some(extension) = whole.extension() {
                free.push(".");
                free.push(extension);
            }
            free
        })
        .find(|free| !taken.contains_key(free))
        .unwrap_or_else(|| name.to_owned())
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

/// Gives a file that came out of an archive the time and the permission bits it had
/// there, without the bits above the nine: what an archive says must not make a
/// program that runs as someone else.
fn dress(target: &Path, modified: Option<SystemTime>, mode: Option<u32>) {
    if let (Some(modified), Ok(file)) = (modified, File::options().write(true).open(target)) {
        let _ = file.set_modified(modified);
    }
    if let Some(mode) = mode {
        let _ = fs::set_permissions(target, fs::Permissions::from_mode(mode & 0o777));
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
    use crate::fs::archive::Archive;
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
        fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
            Local.set_mode(path, mode)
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
            resume: false,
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
    fn a_tree_comes_out_of_an_archive_with_its_links() {
        let (from, to) = (TestDir::new(), TestDir::new());
        crate::fs::archive::tests::zip(
            &from.path().join("a.zip"),
            &[
                ("a.txt", "alpha"),
                ("sub/b.txt", "beta"),
                ("sub/to-a", "->../a.txt"),
            ],
        );
        let inside = Archive::at(&local(from.path()), "a.zip".as_ref()).unwrap();

        let tracker = Tracker::default();
        let out = Job::Copy(transfer(inside.clone(), local(to.path()), Existing::Skip));
        run(&out, &tracker).unwrap();
        assert_eq!(text(to.path().join("a.txt")), "alpha");
        assert_eq!(text(to.path().join("sub/b.txt")), "beta");
        let link = fs::read_link(to.path().join("sub/to-a")).unwrap();
        assert_eq!(link, Path::new("../a.txt"));
        assert_eq!(tracker.state().done, 3);

        // A file that comes out where a link is replaces the link, and leaves alone
        // what the link leads to.
        let kept = from.path().join("kept.txt");
        fs::write(&kept, "kept").unwrap();
        fs::remove_file(to.path().join("a.txt")).unwrap();
        symlink(&kept, to.path().join("a.txt")).unwrap();
        let again = Job::Copy(transfer(
            inside.clone(),
            local(to.path()),
            Existing::Overwrite,
        ));
        run(&again, &Tracker::default()).unwrap();
        assert_eq!(text(kept), "kept");
        assert_eq!(text(to.path().join("a.txt")), "alpha");
        assert!(!to.path().join("a.txt").is_symlink());

        // A server has no links to make, and the archive no file to send in its place.
        let server = FakeServer::start();
        let there = Location {
            backend: Arc::new(server.connect()),
            dir: "/".into(),
        };
        let tracker = Tracker::default();
        run(
            &Job::Copy(transfer(inside, there, Existing::Skip)),
            &tracker,
        )
        .unwrap();
        assert_eq!(text(server.root().join("sub/b.txt")), "beta");
        assert!(!server.root().join("sub/to-a").exists());
        assert_eq!(tracker.state().skipped, 1);
    }

    #[test]
    fn a_tree_goes_into_an_archive_and_out_with_its_times_and_permissions() {
        let (from, back) = (TestDir::new(), TestDir::new());
        let work = from.path().join("work");
        tree(&work);
        let run_me = work.join("sub/run.sh");
        fs::write(&run_me, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&run_me, fs::Permissions::from_mode(0o750)).unwrap();
        let written = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        (File::options().write(true).open(&run_me).unwrap())
            .set_modified(written)
            .unwrap();
        let file = from.path().join("a.zip");
        crate::fs::archive::tests::zip(&file, &[("was/there", "there")]);
        let inside = Archive::at(&local(from.path()), "a.zip".as_ref()).unwrap();

        let tracker = Tracker::default();
        let mut into = transfer(local(from.path()), inside.clone(), Existing::Skip);
        into.entries.retain(|entry| entry.name == "work");
        run(&Job::Copy(into), &tracker).unwrap();
        assert_eq!(tracker.state().done, 4);

        // Read by an archive of its own: what is on the disk.
        let inside = Archive::at(&local(from.path()), "a.zip".as_ref()).unwrap();
        run(
            &Job::Copy(transfer(inside.clone(), local(back.path()), Existing::Skip)),
            &Tracker::default(),
        )
        .unwrap();
        assert_eq!(text(back.path().join("was/there")), "there");
        assert_eq!(text(back.path().join("work/sub/deep/c.txt")), "gamma");
        let came = fs::metadata(back.path().join("work/sub/run.sh")).unwrap();
        assert_eq!(came.permissions().mode() & 0o777, 0o750);
        assert_eq!(came.modified().unwrap(), written);

        let mut gone = inside.clone();
        gone.dir = "/work".into();
        let entries = gone.backend.list(&gone.dir).unwrap();
        let delete = Job::Delete {
            from: gone,
            entries,
            trash: false,
        };
        run(&delete, &Tracker::default()).unwrap();
        let inside = Archive::at(&local(from.path()), "a.zip".as_ref()).unwrap();
        assert!(inside.backend.list(Path::new("/work")).unwrap().is_empty());
    }

    #[test]
    fn what_is_moved_into_an_archive_leaves_its_folder_when_the_archive_has_it() {
        let from = TestDir::new();
        let (work, store) = (from.path().join("work"), from.path().join("store"));
        tree(&work);
        fs::create_dir(&store).unwrap();
        let file = store.join("a.zip");
        crate::fs::archive::tests::zip(&file, &[("in", "x")]);
        let inside = Archive::at(&local(&store), "a.zip".as_ref()).unwrap();

        // The archive cannot be written anew: its folder takes no new file.
        fs::set_permissions(&store, fs::Permissions::from_mode(0o555)).unwrap();
        let moving = Job::Move(transfer(local(&work), inside.clone(), Existing::Skip));
        assert!(run(&moving, &Tracker::default()).is_err());
        assert_eq!(text(work.join("sub/deep/c.txt")), "gamma");
        assert_eq!(text(work.join("a.txt")), "alpha");

        fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
        let moving = Job::Move(transfer(local(&work), inside.clone(), Existing::Skip));
        run(&moving, &Tracker::default()).unwrap();
        assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
        let deep = inside.backend.list(Path::new("/sub/deep")).unwrap();
        assert_eq!(deep[0].name, "c.txt");
    }

    #[test]
    fn an_archive_does_not_go_into_itself() {
        let from = TestDir::new();
        fs::create_dir(from.path().join("holder")).unwrap();
        let file = from.path().join("holder/a.zip");
        crate::fs::archive::tests::zip(&file, &[("in", "x")]);
        fs::write(from.path().join("other.txt"), "x").unwrap();
        let holder = local(&from.path().join("holder"));
        let inside = Archive::at(&holder, "a.zip".as_ref()).unwrap();

        let itself = transfer(holder, inside.clone(), Existing::Skip);
        assert_eq!(itself.refusal(), Some("An archive cannot go into itself"));
        let mut above = transfer(local(from.path()), inside.clone(), Existing::Skip);
        assert_eq!(above.refusal(), Some("An archive cannot go into itself"));
        above.entries.retain(|entry| entry.name == "other.txt");
        assert_eq!(above.refusal(), None);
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
    fn an_older_file_is_overwritten_and_a_newer_one_is_left() {
        let (from, to) = (TestDir::new(), TestDir::new());
        let at = |path: PathBuf, seconds: u64| {
            let when = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(when)
                .unwrap();
        };
        for (name, coming, there) in [("fresh.txt", 2000, 1000), ("stale.txt", 1000, 2000)] {
            fs::write(from.path().join(name), b"coming").unwrap();
            fs::write(to.path().join(name), b"there").unwrap();
            at(from.path().join(name), coming);
            at(to.path().join(name), there);
        }
        let mut older = transfer(local(from.path()), local(to.path()), Existing::Older);
        older.entries = Local.list(from.path()).unwrap();
        let tracker = Tracker::default();
        run(&Job::Copy(older), &tracker).unwrap();
        assert_eq!(text(to.path().join("fresh.txt")), "coming");
        assert_eq!(text(to.path().join("stale.txt")), "there");
        assert_eq!((tracker.state().done, tracker.state().skipped), (1, 1));
    }

    #[test]
    fn both_files_are_kept_under_a_name_that_is_free() {
        let (from, to) = (TestDir::new(), TestDir::new());
        for name in ["a.txt", "a (2).txt", "notes"] {
            fs::write(from.path().join(name), format!("new {name}")).unwrap();
        }
        fs::write(to.path().join("a.txt"), b"old").unwrap();
        fs::write(to.path().join("notes"), b"old").unwrap();
        let mut keep = transfer(local(from.path()), local(to.path()), Existing::Rename);
        keep.entries = Local.list(from.path()).unwrap();
        keep.entries.sort_by(|a, b| a.name.cmp(&b.name));
        run(&Job::Move(keep), &Tracker::default()).unwrap();

        assert_eq!(text(to.path().join("a.txt")), "old");
        assert_eq!(text(to.path().join("notes")), "old");
        assert_eq!(text(to.path().join("notes (2)")), "new notes");
        // `a (2).txt` went over first under its own name, so `a.txt` got the next one.
        assert_eq!(text(to.path().join("a (2).txt")), "new a (2).txt");
        assert_eq!(text(to.path().join("a (3).txt")), "new a.txt");
        assert_eq!(fs::read_dir(from.path()).unwrap().count(), 0, "all moved");
    }

    #[test]
    fn a_job_that_asks_waits_for_each_answer_or_takes_one_for_the_rest() {
        let (from, to) = (TestDir::new(), TestDir::new());
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(from.path().join(name), b"new").unwrap();
            fs::write(to.path().join(name), b"old").unwrap();
        }
        let mut ask = transfer(local(from.path()), local(to.path()), Existing::Ask);
        ask.entries = Local.list(from.path()).unwrap();
        ask.entries.sort_by(|a, b| a.name.cmp(&b.name));
        let tracker = Tracker::default();
        let asked = |name: &str| loop {
            match tracker.state().asking {
                Some(clash) if clash.target.ends_with(name) => {
                    assert_eq!(clash.coming.0, 3);
                    break;
                }
                _ => thread::sleep(Duration::from_millis(5)),
            }
        };
        thread::scope(|scope| {
            let job = scope.spawn(|| run(&Job::Copy(ask), &tracker));
            // Not asked: nothing to answer.
            tracker.answer(Existing::Overwrite, true);
            asked("a.txt");
            tracker.answer(Existing::Skip, false);
            asked("b.txt");
            tracker.answer(Existing::Overwrite, true);
            job.join().unwrap().unwrap();
        });
        assert_eq!(text(to.path().join("a.txt")), "old");
        assert_eq!(text(to.path().join("b.txt")), "new");
        assert_eq!(
            text(to.path().join("c.txt")),
            "new",
            "as for the one before"
        );
        assert_eq!(tracker.state().asking, None);

        // Cancel is an answer too.
        fs::write(to.path().join("a.txt"), b"old").unwrap();
        let mut ask = transfer(local(from.path()), local(to.path()), Existing::Ask);
        ask.entries = Local.list(from.path()).unwrap();
        let tracker = Tracker::default();
        thread::scope(|scope| {
            let job = scope.spawn(|| run(&Job::Copy(ask), &tracker));
            while tracker.state().asking.is_none() {
                thread::sleep(Duration::from_millis(5));
            }
            tracker.cancel();
            assert_eq!(job.join().unwrap().unwrap_err().to_string(), CANCELLED);
        });
        assert_eq!(tracker.state().asking, None);
    }

    #[test]
    fn a_transfer_that_is_resumed_sends_only_what_did_not_get_over() {
        let (from, to) = (TestDir::new(), TestDir::new());
        fs::write(from.path().join("whole.bin"), b"12345678").unwrap();
        fs::write(from.path().join("part.bin"), b"12345678").unwrap();
        fs::write(from.path().join("missing.bin"), b"12345678").unwrap();
        // As a copy that stopped in the second file left it.
        fs::copy(from.path().join("whole.bin"), to.path().join("whole.bin")).unwrap();
        fs::write(to.path().join("part.bin"), b"123").unwrap();

        let mut again = transfer(local(from.path()), local(to.path()), Existing::Overwrite);
        again.entries = Local.list(from.path()).unwrap();
        let tracker = Tracker::default();
        run(&Job::Copy(again).resumed(), &tracker).unwrap();
        let state = tracker.state();
        assert_eq!((state.done, state.skipped, state.bytes), (2, 1, 16));
        assert_eq!(text(to.path().join("part.bin")), "12345678");
        assert_eq!(text(to.path().join("missing.bin")), "12345678");
    }

    #[test]
    fn a_move_that_is_resumed_leaves_out_what_is_gone_from_the_source() {
        let (from, to) = (TestDir::new(), TestDir::new());
        fs::write(from.path().join("a.txt"), b"alpha").unwrap();
        fs::write(from.path().join("b.txt"), b"beta").unwrap();
        let mut again = transfer(local(from.path()), elsewhere(to.path()), Existing::Skip);
        again.entries = Local.list(from.path()).unwrap();
        // As the first run left it: `a.txt` went over, and then the line dropped.
        fs::rename(from.path().join("a.txt"), to.path().join("a.txt")).unwrap();

        let tracker = Tracker::default();
        run(&Job::Move(again).resumed(), &tracker).unwrap();
        assert_eq!(tracker.state().done, 1);
        assert_eq!(text(to.path().join("b.txt")), "beta");
        assert_eq!(fs::read_dir(from.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_folder_is_compared_and_then_brought_up_to_date() {
        let (from, to) = (TestDir::new(), TestDir::new());
        let at = |path: PathBuf, seconds: u64| {
            let when = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(when).unwrap();
        };
        let both = |name: &str, coming: (&str, u64), there: (&str, u64)| {
            for (dir, (content, seconds)) in [(&from, coming), (&to, there)] {
                fs::write(dir.path().join(name), content).unwrap();
                at(dir.path().join(name), seconds);
            }
        };
        fs::create_dir(from.path().join("sub")).unwrap();
        fs::create_dir(to.path().join("sub")).unwrap();
        fs::create_dir(from.path().join("fresh")).unwrap();
        fs::write(from.path().join("fresh/inside.txt"), b"12345").unwrap();
        fs::write(from.path().join("new.txt"), b"123").unwrap();
        fs::write(to.path().join("only-there.txt"), b"x").unwrap();
        both("same.txt", ("equal", 1000), ("equal", 1000));
        both("sub/behind.txt", ("newer!", 2000), ("old", 1000));
        both("cut-short.txt", ("whole file", 1000), ("who", 1000));
        both("ahead.txt", ("old", 1000), ("changed there", 2000));

        let (found, entries) = compare(&local(from.path()), &local(to.path())).unwrap();
        let expected = Comparison {
            new: 2,
            outdated: 2,
            same: 1,
            newer_there: 1,
            only_there: 1,
            bytes: 5 + 3 + 6 + 10,
        };
        assert_eq!(found, expected);
        assert_eq!(found.to_send(), 4);

        let update = Transfer {
            from: local(from.path()),
            entries,
            to: local(to.path()),
            existing: Existing::Outdated,
            resume: false,
        };
        let tracker = Tracker::default();
        run(&Job::Copy(update), &tracker).unwrap();
        assert_eq!((tracker.state().done, tracker.state().bytes), (4, 24));
        assert_eq!(text(to.path().join("sub/behind.txt")), "newer!");
        assert_eq!(text(to.path().join("cut-short.txt")), "whole file");
        assert_eq!(text(to.path().join("ahead.txt")), "changed there");
        assert_eq!(text(to.path().join("only-there.txt")), "x");

        let (after, _) = compare(&local(from.path()), &local(to.path())).unwrap();
        assert_eq!(after.to_send(), 0);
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
        assert_eq!(same.refusal(), Some("It is in that folder already"));
        let alias = transfer(
            local(dir.path()),
            local(&dir.path().join("alias")),
            Existing::Overwrite,
        );
        assert_eq!(alias.refusal(), Some("It is in that folder already"));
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
