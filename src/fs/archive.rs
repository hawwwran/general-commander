//! An archive shown as a folder: a zip, or a tar with nothing, gzip, bzip2, xz or zstd
//! around it. The archive is a file on the local disk. What it holds is read once into a
//! tree of members, and read again when the file is another than it was.
//!
//! What is done to an archive is done to the tree of members first: a file that comes
//! in waits in the scratch directory. The archive file is then written anew beside the
//! old one and put in its place, once for all a copy or a delete did, so the archive on
//! the disk is whole at every moment. See [`Backend::hold`].
//!
//! Nothing in an archive is trusted. A member's path is taken apart into plain names, so
//! one with `..` in it cannot name a place outside the archive, and a member below
//! something that is not a folder is left out: nothing is ever written through a link
//! that came out of the archive.

mod tarred;
mod zipped;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Bound;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use super::{Backend, Entry, Location, Progress, pump};
use crate::scratch;

/// Whether Enter on a file of that name goes into it. The name decides and not the
/// content: a text document or a program's package is a zip inside, and Enter on one
/// is to open it.
pub fn goes_by_name(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_lowercase();
    ENDINGS
        .iter()
        .any(|ending| name.len() > ending.len() && name.ends_with(ending))
}

const ENDINGS: [&str; 11] = [
    ".zip", ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tbz", ".tar.xz", ".txz", ".tar.zst",
    ".tzst",
];

/// Whether the file can be gone into: by its name, or by the type its content has,
/// where that is known. A package or a document that is a zip inside is one too.
pub fn is_one(name: &OsStr, kind: Option<&str>) -> bool {
    const KINDS: [&str; 13] = [
        "application/zip",
        "application/java-archive",
        "application/x-java-archive",
        "application/epub+zip",
        "application/vnd.android.package-archive",
        "application/x-tar",
        "application/x-compressed-tar",
        "application/x-bzip-compressed-tar",
        "application/x-bzip2-compressed-tar",
        "application/x-xz-compressed-tar",
        "application/x-zstd-compressed-tar",
        "application/vnd.oasis.opendocument.text",
        "application/vnd.oasis.opendocument.spreadsheet",
    ];
    let by_kind = kind.is_some_and(|kind| {
        KINDS.contains(&kind) || kind.starts_with("application/vnd.openxmlformats-officedocument.")
    });
    goes_by_name(name) || by_kind
}

/// The archive's name without what says that it is one: the name of the folder it
/// is unpacked into.
fn stem(name: &OsStr) -> OsString {
    let text = name.to_string_lossy();
    let lower = text.to_lowercase();
    let ending = ENDINGS.iter().find(|ending| lower.ends_with(*ending));
    match ending {
        Some(ending)
            if text.len() > ending.len() && text.is_char_boundary(text.len() - ending.len()) =>
        {
            text[..text.len() - ending.len()].into()
        }
        _ => (Path::new(name).file_stem()).map_or_else(|| name.to_owned(), OsStr::to_owned),
    }
}

/// What unpacking the archive `name` of the folder `holder` into `target` copies,
/// and where to: all at its top, into a folder named after the archive, which is
/// made when it is not there. An archive with one thing at its top is unpacked
/// into `target` itself: the folder would only wrap it. Blocks.
pub fn unpacking(
    holder: &Location,
    name: &OsStr,
    target: &Location,
) -> io::Result<(Location, Vec<Entry>, Location)> {
    let inside = Archive::at(holder, name)
        .ok_or_else(|| io::Error::other("Only an archive on the local disk is unpacked"))?;
    let entries = inside.backend.list(&inside.dir)?;
    if entries.len() <= 1 {
        return Ok((inside, entries, target.clone()));
    }
    let folder = stem(name);
    let into = target.child(&folder);
    let there = target.backend.list(&target.dir)?;
    match there.iter().find(|entry| entry.name == folder) {
        Some(entry) if entry.is_dir => {}
        Some(_) => {
            let text = format!("A file is in the way at {}", into.dir.display());
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, text));
        }
        None => target.backend.make_dir(&into.dir)?,
    }
    Ok((inside, entries, into))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Zip,
    Tar(Packing),
}

/// What a tar is compressed with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Packing {
    None,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

impl Format {
    /// By how the file begins, whatever its name.
    fn of(file: &Path) -> io::Result<Self> {
        let mut start = [0u8; 512];
        let mut count = 0;
        let mut file = File::open(file)?;
        while count < start.len() {
            match file.read(&mut start[count..])? {
                0 => break,
                more => count += more,
            }
        }
        let start = &start[..count];
        let packing = [
            (&b"\x1f\x8b"[..], Packing::Gzip),
            (b"BZh", Packing::Bzip2),
            (b"\xfd7zXZ\0", Packing::Xz),
            (b"\x28\xb5\x2f\xfd", Packing::Zstd),
        ]
        .into_iter()
        .find(|(magic, _)| start.starts_with(magic));
        if let Some((_, packing)) = packing {
            Ok(Self::Tar(packing))
        } else if start.starts_with(b"PK\x03\x04") || start.starts_with(b"PK\x05\x06") {
            Ok(Self::Zip)
        } else if tarred::begins(start) {
            Ok(Self::Tar(Packing::None))
        } else {
            Err(io::Error::other("Not an archive that can be looked into"))
        }
    }
}

#[derive(Debug, Clone)]
struct Member {
    kind: Kind,
    size: u64,
    modified: Option<SystemTime>,
    mode: Option<u32>,
    origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Dir,
    File,
    /// With what it points to, where the list of members tells: in a tar. In a zip
    /// that is the member's content.
    Link(Option<PathBuf>),
}

#[derive(Debug, Clone)]
enum Origin {
    /// In the archive file: the member's place in the order of its members, and for
    /// a tar where its content begins once the tar is unpacked. Without that place
    /// the content is found by reading the tar from its start.
    Stored { ordinal: usize, at: Option<u64> },
    /// A folder the archive has no member for: paths of others go through it, or it
    /// was made since.
    Bare,
    /// A file that came in since the archive was read: its content waits in this
    /// file of the scratch directory.
    Waiting(PathBuf),
}

impl Member {
    fn dir() -> Self {
        Self {
            kind: Kind::Dir,
            size: 0,
            modified: None,
            mode: None,
            origin: Origin::Bare,
        }
    }

    /// Removes what the member keeps outside the archive.
    fn forget(self) {
        if let Origin::Waiting(spool) = self.origin {
            scratch::discard(&spool);
        }
    }
}

/// The members by their paths from the root of the archive. A path sorts before all
/// below it and those sort together, so a folder's content is one run of the map.
///
/// The flag says that the archive holds something that is not among them: a member
/// that was left out. Writing the archive anew from them would lose it.
#[derive(Debug, Default)]
struct Members(BTreeMap<PathBuf, Member>, bool);

impl Members {
    /// Takes the member in, with the folders its path goes through. False where the
    /// path goes through something that is not a folder, or the member would take
    /// the place of a folder or a folder that of a file: such a member is left out.
    fn put(&mut self, path: PathBuf, member: Member) -> bool {
        let put = self.place(path, member);
        self.1 |= !put;
        put
    }

    fn leave_out(&mut self) {
        self.1 = true;
    }

    fn place(&mut self, path: PathBuf, member: Member) -> bool {
        for above in path.ancestors().skip(1) {
            if above.as_os_str().is_empty() {
                break;
            }
            if self
                .0
                .get(above)
                .is_some_and(|there| there.kind != Kind::Dir)
            {
                return false;
            }
        }
        match self.0.get(&path) {
            Some(there) if (there.kind == Kind::Dir) != (member.kind == Kind::Dir) => return false,
            _ => {}
        }
        for above in path.ancestors().skip(1) {
            if above.as_os_str().is_empty() {
                break;
            }
            self.0.entry(above.to_owned()).or_insert_with(Member::dir);
        }
        // Of two members of one name the later one counts, and the earlier is lost.
        if let Some(before) = self.0.insert(path, member) {
            self.1 |= before.kind != Kind::Dir;
        }
        true
    }

    fn get(&self, path: &Path) -> Option<&Member> {
        self.0.get(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.as_os_str().is_empty()
            || self
                .get(path)
                .is_some_and(|member| member.kind == Kind::Dir)
    }

    fn all(&self) -> impl Iterator<Item = (&Path, &Member)> {
        self.0.iter().map(|(path, member)| (path.as_path(), member))
    }

    /// Whether a member can be put at `path`: its folder is there, and no folder is
    /// in its place.
    fn has_room(&self, path: &Path) -> io::Result<()> {
        let above = path.parent().unwrap_or(Path::new(""));
        if !self.is_dir(above) {
            return Err(missing(above));
        }
        if self.is_dir(path) {
            return Err(io::Error::other(format!("{} is a folder", path.display())));
        }
        Ok(())
    }

    /// Moves the member and all below it to another path.
    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        if !self.0.contains_key(from) {
            return Err(missing(from));
        }
        if self.0.contains_key(to) || to.starts_with(from) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} is in the way", to.display()),
            ));
        }
        let above = to.parent().unwrap_or(Path::new(""));
        if !self.is_dir(above) {
            return Err(missing(above));
        }
        let moved: Vec<PathBuf> = std::iter::once(from)
            .chain(self.below(from).map(|(path, _)| path))
            .map(Path::to_owned)
            .collect();
        for path in moved {
            let below = path.strip_prefix(from).unwrap_or(Path::new(""));
            let new = if below.as_os_str().is_empty() {
                to.to_owned()
            } else {
                to.join(below)
            };
            if let Some(member) = self.0.remove(&path) {
                self.0.insert(new, member);
            }
        }
        Ok(())
    }

    /// All that is below `dir`, however deep.
    fn below<'a>(&'a self, dir: &'a Path) -> impl Iterator<Item = (&'a Path, &'a Member)> {
        self.0
            .range::<Path, _>((Bound::Excluded(dir), Bound::Unbounded))
            .take_while(move |(path, _)| path.starts_with(dir))
            .map(|(path, member)| (path.as_path(), member))
    }

    fn children<'a>(&'a self, dir: &'a Path) -> impl Iterator<Item = (&'a OsStr, &'a Member)> {
        self.below(dir)
            .filter(move |(path, _)| path.parent() == Some(dir))
            .filter_map(|(path, member)| Some((path.file_name()?, member)))
    }
}

/// The path as plain names from the root of the archive, or None for one that is not
/// to be trusted: with `..` in it, or naming nothing.
fn clean(path: &Path) -> Option<PathBuf> {
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => plain.push(name),
            Component::CurDir | Component::RootDir => {}
            Component::ParentDir | Component::Prefix(_) => return None,
        }
    }
    (!plain.as_os_str().is_empty()).then_some(plain)
}

/// A path of a [`Location`] in the archive, which is from `/`, as the members have it.
fn inside(path: &Path) -> io::Result<PathBuf> {
    if path == Path::new("/") {
        return Ok(PathBuf::new());
    }
    clean(path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is no path in an archive", path.display()),
        )
    })
}

/// What tells one state of the archive file from another.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: Option<SystemTime>,
    inode: u64,
}

impl Stamp {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            inode: metadata.ino(),
        }
    }
}

#[derive(Debug)]
struct Loaded {
    stamp: Stamp,
    format: Format,
    members: Members,
    /// The tar without its compression, in the scratch directory: made when the
    /// first member is read, as a compressed tar can only be read from its start.
    unpacked: Option<PathBuf>,
    /// The members are no longer those of the file: it is to be written anew.
    changed: bool,
    /// Why the archive cannot be written anew, where it cannot.
    fixed: Option<&'static str>,
}

impl Drop for Loaded {
    fn drop(&mut self) {
        if let Some(unpacked) = &self.unpacked {
            scratch::discard(unpacked);
        }
        for member in std::mem::take(&mut self.members.0).into_values() {
            member.forget();
        }
    }
}

#[derive(Debug, Default)]
struct State {
    loaded: Option<Loaded>,
    /// How many are at work that asked for the changes to be held back.
    holds: u32,
}

/// Where a member's content is read from, found while the archive is held and read
/// after it is let go: a long copy does not keep the pane from listing.
enum Source {
    Zip(File, usize),
    /// So many bytes of the file from that place on.
    Span(File, u64, u64),
    Tar(File, Packing, usize),
}

const A_COPY: &str = "This is a copy of the archive to look into: it cannot be changed";

#[derive(Debug)]
pub struct Archive {
    file: PathBuf,
    /// The folder the archive is in.
    outside: Location,
    name: OsString,
    /// The file is a copy in the scratch directory of an archive that is somewhere
    /// else, and goes with the last use of it.
    copy: bool,
    state: Mutex<State>,
}

impl Archive {
    /// The root of the archive `name` in the folder `outside`. None where that folder
    /// is not on the local disk: see [`Archive::of_copy`].
    pub fn at(outside: &Location, name: &OsStr) -> Option<Location> {
        let file = outside.backend.local_path(&outside.dir.join(name))?;
        Some(Self::root(file, outside, name, false))
    }

    /// The root of the archive `name` in the folder `outside`, read from `copy`, a
    /// copy of it in the scratch directory.
    pub fn of_copy(outside: &Location, name: &OsStr, copy: PathBuf) -> Location {
        Self::root(copy, outside, name, true)
    }

    fn root(file: PathBuf, outside: &Location, name: &OsStr, copy: bool) -> Location {
        Location {
            backend: Arc::new(Self {
                file,
                outside: outside.clone(),
                name: name.to_owned(),
                copy,
                state: Mutex::default(),
            }),
            dir: PathBuf::from("/"),
        }
    }

    /// What the archive holds, read anew where the file changed. Members that wait
    /// to be written are kept as they are: writing them says that the file changed.
    fn fresh<'a>(&self, state: &'a mut State) -> io::Result<&'a mut Loaded> {
        let stamp = Stamp::of(&fs::metadata(&self.file)?);
        let stale = |loaded: &Loaded| !loaded.changed && loaded.stamp != stamp;
        if state.loaded.as_ref().is_none_or(stale) {
            state.loaded = None;
            let format = Format::of(&self.file)?;
            let members = match format {
                Format::Zip => zipped::index(&self.file)?,
                Format::Tar(packing) => tarred::index(&self.file, packing)?,
            };
            let in_pieces = |(_, member): (&Path, &Member)| {
                matches!(member.origin, Origin::Stored { at: None, .. })
            };
            let fixed = match format {
                Format::Tar(Packing::Zstd) => Some("A tar with zstd around it can only be read"),
                Format::Tar(_) if members.all().any(in_pieces) => {
                    Some("A tar with sparse files in it can only be read")
                }
                _ if members.1 => {
                    Some("The archive holds members that are not shown, and can only be read")
                }
                _ => None,
            };
            state.loaded = Some(Loaded {
                stamp,
                format,
                members,
                unpacked: None,
                changed: false,
                fixed,
            });
        }
        (state.loaded.as_mut()).ok_or_else(|| io::Error::other("The archive was not read"))
    }

    /// Does `work` on what the archive holds.
    fn with<T>(&self, work: impl FnOnce(&mut Loaded) -> io::Result<T>) -> io::Result<T> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        work(self.fresh(&mut state)?)
    }

    /// Why nothing can be changed in the archive, where nothing can.
    fn writable(&self, loaded: &Loaded) -> io::Result<()> {
        match loaded.fixed.or(self.copy.then_some(A_COPY)) {
            Some(why) => Err(io::Error::new(io::ErrorKind::Unsupported, why)),
            None => Ok(()),
        }
    }

    /// Changes the members, and writes the archive anew unless that is held back.
    fn change(&self, work: impl FnOnce(&mut Members) -> io::Result<()>) -> io::Result<()> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let loaded = self.fresh(&mut state)?;
        self.writable(loaded)?;
        work(&mut loaded.members)?;
        loaded.changed = true;
        if state.holds == 0 {
            self.commit(&mut state)
        } else {
            Ok(())
        }
    }

    /// Writes the archive anew with the members as they are now. Whether that works
    /// or not, what waited is let go and the file is read again at the next use: a
    /// pane must not show what the disk does not have.
    fn commit(&self, state: &mut State) -> io::Result<()> {
        let Some(loaded) = state.loaded.take_if(|loaded| loaded.changed) else {
            return Ok(());
        };
        let original = self.opened(&loaded)?;
        let permissions = original.metadata()?.permissions();
        let mut name = OsString::from(".");
        name.push(self.file.file_name().unwrap_or_default());
        name.push(format!(".{}.part", std::process::id()));
        let part = self.file.with_file_name(name);
        let _ = fs::remove_file(&part);
        let written = (File::options().write(true).create_new(true).open(&part))
            .and_then(|new| match loaded.format {
                Format::Zip => zipped::write(original, new, &loaded.members),
                Format::Tar(packing) => tarred::write(original, packing, new, &loaded.members),
            })
            .and_then(|()| fs::set_permissions(&part, permissions))
            .and_then(|()| fs::rename(&part, &self.file));
        if written.is_err() {
            let _ = fs::remove_file(&part);
        }
        written
    }

    /// The archive file, opened, and known to be the one the members were read from:
    /// a member's place in another state of the file is the place of something else.
    fn opened(&self, loaded: &Loaded) -> io::Result<File> {
        let file = File::open(&self.file)?;
        if Stamp::of(&file.metadata()?) != loaded.stamp {
            return Err(io::Error::other("The archive changed while it was read"));
        }
        Ok(file)
    }

    fn source(&self, loaded: &mut Loaded, path: &Path) -> io::Result<Source> {
        let member = loaded.members.get(path).ok_or_else(|| missing(path))?;
        let (ordinal, at) = match (&member.kind, &member.origin) {
            (Kind::File, Origin::Stored { ordinal, at }) => (*ordinal, *at),
            (Kind::File, Origin::Waiting(spool)) => {
                return Ok(Source::Span(File::open(spool)?, 0, member.size));
            }
            (Kind::Link(_), _) => {
                return Err(io::Error::other(format!(
                    "{} is a link, and has no content of its own",
                    path.display()
                )));
            }
            _ => return Err(io::Error::other(format!("{} is a folder", path.display()))),
        };
        let size = member.size;
        match (loaded.format, at) {
            (Format::Zip, _) => Ok(Source::Zip(self.opened(loaded)?, ordinal)),
            (Format::Tar(Packing::None), Some(at)) => {
                Ok(Source::Span(self.opened(loaded)?, at, size))
            }
            (Format::Tar(packing), Some(at)) => {
                if loaded.unpacked.is_none() {
                    loaded.unpacked = Some(tarred::unpack(self.opened(loaded)?, packing)?);
                }
                let unpacked = loaded.unpacked.as_deref().unwrap_or(&self.file);
                Ok(Source::Span(File::open(unpacked)?, at, size))
            }
            (Format::Tar(packing), None) => Ok(Source::Tar(self.opened(loaded)?, packing, ordinal)),
        }
    }
}

impl Drop for Archive {
    fn drop(&mut self) {
        if self.copy {
            scratch::discard(&self.file);
        }
    }
}

fn missing(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{} is not in the archive", path.display()),
    )
}

impl Backend for Archive {
    fn label(&self) -> String {
        self.outside.child(&self.name).title()
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        let dir = inside(dir)?;
        self.with(|loaded| {
            if !loaded.members.is_dir(&dir) {
                return Err(missing(&dir));
            }
            Ok(loaded
                .members
                .children(&dir)
                .map(|(name, member)| Entry {
                    name: name.to_owned(),
                    is_dir: member.kind == Kind::Dir,
                    is_link: matches!(member.kind, Kind::Link(_)),
                    size: member.size,
                    modified: member.modified,
                    executable: member.kind == Kind::File
                        && member.mode.is_some_and(|mode| mode & 0o111 != 0),
                    protected: false,
                    mode: member.mode,
                    kind: None,
                })
                .collect())
        })
    }

    fn local_path(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    fn read(&self, path: &Path, sink: &mut dyn Write, progress: Progress) -> io::Result<()> {
        let path = inside(path)?;
        match self.with(|loaded| self.source(loaded, &path))? {
            Source::Zip(file, ordinal) => zipped::read(file, ordinal, sink, progress),
            Source::Span(mut file, at, size) => {
                file.seek(SeekFrom::Start(at))?;
                pump(&mut file.take(size), sink, progress)
            }
            Source::Tar(file, packing, ordinal) => {
                tarred::read(file, packing, ordinal, sink, progress)
            }
        }
    }

    fn write(&self, path: &Path, source: &mut dyn Read, progress: Progress) -> io::Result<()> {
        let path = inside(path)?;
        self.with(|loaded| {
            self.writable(loaded)?;
            loaded.members.has_room(&path)
        })?;
        // The content waits outside the archive, read while the archive is not held.
        let spool = scratch::file(path.file_name().unwrap_or_default())?;
        let spooled = File::create(&spool).and_then(|mut file| {
            pump(source, &mut file, progress)?;
            Ok(file.metadata()?.len())
        });
        let taken = spooled.and_then(|size| {
            let mut member = Some(Member {
                kind: Kind::File,
                size,
                modified: Some(SystemTime::now()),
                mode: None,
                origin: Origin::Waiting(spool.clone()),
            });
            let taken = self.change(|members| {
                members.has_room(&path)?;
                if let Some(member) = member.take()
                    && let Some(before) = members.0.insert(path.clone(), member)
                {
                    before.forget();
                }
                Ok(())
            });
            // A member that did not get in still has its file.
            if let Some(member) = member {
                member.forget();
            }
            taken
        });
        if taken.is_err() {
            scratch::discard(&spool);
        }
        taken
    }

    fn has_file(&self, path: &Path) -> io::Result<bool> {
        let path = inside(path)?;
        self.with(|loaded| {
            let found = loaded.members.get(&path);
            Ok(found.is_some_and(|member| member.kind != Kind::Dir))
        })
    }

    fn make_dir(&self, path: &Path) -> io::Result<()> {
        let path = inside(path)?;
        self.change(|members| {
            members.has_room(&path)?;
            if members.get(&path).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is in the way", path.display()),
                ));
            }
            members.0.insert(path, Member::dir());
            Ok(())
        })
    }

    fn set_mode(&self, _path: &Path, _mode: u32) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Permissions are not changed inside an archive",
        ))
    }

    fn set_attributes(
        &self,
        path: &Path,
        modified: Option<SystemTime>,
        mode: Option<u32>,
    ) -> io::Result<()> {
        let path = inside(path)?;
        self.with(|loaded| {
            if let Some(member) = loaded.members.0.get_mut(&path)
                && matches!(member.origin, Origin::Waiting(_))
            {
                member.modified = modified.or(member.modified);
                member.mode = mode.map(|mode| mode & 0o777);
            }
            Ok(())
        })
    }

    fn keeps_attributes(&self) -> bool {
        true
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        let path = inside(path)?;
        self.change(|members| {
            if members.is_dir(&path) {
                return Err(io::Error::other(format!("{} is a folder", path.display())));
            }
            members
                .0
                .remove(&path)
                .ok_or_else(|| missing(&path))?
                .forget();
            Ok(())
        })
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        let path = inside(path)?;
        self.change(|members| {
            if !members.is_dir(&path) || path.as_os_str().is_empty() {
                return Err(missing(&path));
            }
            if members.below(&path).next().is_some() {
                return Err(io::Error::other(format!("{} is not empty", path.display())));
            }
            members.0.remove(&path);
            Ok(())
        })
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (inside(from)?, inside(to)?);
        self.change(|members| members.rename(&from, &to))
    }

    fn hold(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.holds += 1;
        true
    }

    fn settle(&self) -> io::Result<()> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.holds = state.holds.saturating_sub(1);
        if state.holds == 0 {
            self.commit(&mut state)
        } else {
            Ok(())
        }
    }

    fn outside(&self) -> Option<(Location, OsString)> {
        Some((self.outside.clone(), self.name.clone()))
    }

    fn link_target(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        let path = inside(path)?;
        let (told, zipped) = self.with(|loaded| {
            let member = loaded.members.get(&path).ok_or_else(|| missing(&path))?;
            let ordinal = match (&member.kind, &member.origin) {
                (Kind::Link(Some(target)), _) => return Ok((Some(target.clone()), None)),
                (Kind::Link(None), Origin::Stored { ordinal, .. }) => *ordinal,
                _ => return Ok((None, None)),
            };
            Ok((None, Some((self.opened(loaded)?, ordinal))))
        })?;
        match zipped {
            Some((file, ordinal)) => zipped::link_target(file, ordinal).map(Some),
            None => Ok(told),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use std::io::Cursor;
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::testdir::TestDir;

    /// A zip of these members at `file`: a name ending in `/` is a folder, and a
    /// content of `->target` makes a link.
    pub fn zip(file: &Path, members: &[(&str, &str)]) {
        use zip::write::SimpleFileOptions;
        let mut writer = zip::ZipWriter::new(File::create(file).unwrap());
        let options = SimpleFileOptions::default();
        for (name, content) in members {
            if name.ends_with('/') {
                writer.add_directory(*name, options).unwrap();
            } else if let Some(target) = content.strip_prefix("->") {
                writer.add_symlink(*name, target, options).unwrap();
            } else {
                writer
                    .start_file(*name, options.unix_permissions(0o755))
                    .unwrap();
                writer.write_all(content.as_bytes()).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    /// A tar of these members, as [`zip`] takes them, with nothing around it.
    pub fn tar(members: &[(&str, &str)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, content) in members {
            let mut header = tar::Header::new_gnu();
            header.set_mtime(1_700_000_000);
            header.set_mode(0o644);
            if name.ends_with('/') {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_size(0);
                header.set_path(name).unwrap();
                header.set_cksum();
                builder.append(&header, io::empty()).unwrap();
            } else if let Some(target) = content.strip_prefix("->") {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                builder.append_link(&mut header, name, target).unwrap();
            } else {
                header.set_size(content.len() as u64);
                // Written into the header as it is: the builder refuses `..`.
                let field = &mut header.as_old_mut().name;
                field[..name.len()].copy_from_slice(name.as_bytes());
                header.set_cksum();
                builder.append(&header, content.as_bytes()).unwrap();
            }
        }
        builder.into_inner().unwrap()
    }

    fn opened(dir: &TestDir, name: &str) -> Location {
        Archive::at(&Location::local(dir.path().to_owned()), OsStr::new(name)).unwrap()
    }

    fn names(location: &Location) -> Vec<String> {
        let mut names: Vec<String> = (location.backend.list(&location.dir).unwrap())
            .iter()
            .map(|entry| {
                let slash = if entry.is_dir { "/" } else { "" };
                format!("{}{slash}", entry.name.display())
            })
            .collect();
        names.sort();
        names
    }

    fn content(location: &Location, name: &str) -> io::Result<String> {
        let mut read = Vec::new();
        let path = location.dir.join(name);
        (location.backend).read(&path, &mut read, &mut |_| Ok(()))?;
        Ok(String::from_utf8(read).unwrap())
    }

    #[test]
    fn the_name_tells_what_enter_goes_into() {
        for name in [
            "a.zip",
            "A.ZIP",
            "src.tar.gz",
            "src.tgz",
            "x.tar",
            "x.tar.zst",
        ] {
            assert!(goes_by_name(OsStr::new(name)), "{name}");
        }
        for name in ["letter.docx", "app.jar", "notes.gz", ".zip", "zip"] {
            assert!(!goes_by_name(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn an_archive_is_unpacked_into_a_folder_of_its_name() {
        assert_eq!(stem(OsStr::new("src.tar.gz")), "src");
        assert_eq!(stem(OsStr::new("Pack.ZIP")), "Pack");
        assert_eq!(stem(OsStr::new("book.epub")), "book");
        assert!(is_one(OsStr::new("x.tgz"), None));
        assert!(is_one(
            OsStr::new("book.epub"),
            Some("application/epub+zip")
        ));
        assert!(!is_one(OsStr::new("notes.txt"), Some("text/plain")));

        let (dir, to) = (TestDir::new(), TestDir::new());
        zip(&dir.path().join("many.zip"), &[("a", "a"), ("b", "b")]);
        zip(&dir.path().join("one.zip"), &[("only/a", "a")]);
        let holder = Location::local(dir.path().to_owned());
        let target = Location::local(to.path().to_owned());

        let (_, entries, into) = unpacking(&holder, OsStr::new("many.zip"), &target).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(into.dir, to.path().join("many"));
        assert!(into.dir.is_dir());
        // The folder that is there is taken as it is.
        assert!(unpacking(&holder, OsStr::new("many.zip"), &target).is_ok());

        let (_, entries, into) = unpacking(&holder, OsStr::new("one.zip"), &target).unwrap();
        assert_eq!((entries.len(), into.dir.as_path()), (1, to.path()));
    }

    #[test]
    fn a_zip_is_listed_folder_by_folder_and_its_files_are_read() {
        let dir = TestDir::new();
        zip(
            &dir.path().join("a.zip"),
            &[
                ("top.txt", "top"),
                ("docs/", ""),
                ("docs/deep/note.txt", "note"),
            ],
        );
        let root = opened(&dir, "a.zip");
        assert_eq!(names(&root), ["docs/", "top.txt"]);
        let docs = root.child(OsStr::new("docs"));
        assert_eq!(names(&docs), ["deep/"]);
        let deep = docs.child(OsStr::new("deep"));
        assert_eq!(content(&deep, "note.txt").unwrap(), "note");
        assert_eq!(content(&root, "top.txt").unwrap(), "top");
        let top = &root.backend.list(&root.dir).unwrap()[1];
        assert!(top.executable && top.mode == Some(0o755) && top.modified.is_some());
        assert!(root.backend.has_file(Path::new("/top.txt")).unwrap());
        assert!(!root.backend.has_file(Path::new("/docs")).unwrap());
        assert!(root.backend.list(Path::new("/nowhere")).is_err());
    }

    #[test]
    fn leaving_the_root_leads_to_the_folder_the_archive_is_in() {
        let dir = TestDir::new();
        zip(&dir.path().join("a.zip"), &[("in/file", "x")]);
        let root = opened(&dir, "a.zip");
        assert_eq!(root.title(), format!("{}/a.zip/", dir.path().display()));
        let (above, left) = root.up().unwrap();
        assert_eq!(above.dir, dir.path());
        assert!(above.is_local());
        assert_eq!(left.as_deref(), Some(OsStr::new("a.zip")));
        let (above, left) = root.child(OsStr::new("in")).up().unwrap();
        assert_eq!(above.dir, Path::new("/"));
        assert_eq!(left.as_deref(), Some(OsStr::new("in")));
    }

    fn packed(packing: Packing, plain: &[u8]) -> Vec<u8> {
        match packing {
            Packing::None => plain.to_vec(),
            Packing::Gzip => {
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                encoder.write_all(plain).unwrap();
                encoder.finish().unwrap()
            }
            Packing::Bzip2 => {
                let mut encoder =
                    bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
                encoder.write_all(plain).unwrap();
                encoder.finish().unwrap()
            }
            Packing::Xz => {
                let options = lzma_rust2::XzOptions::with_preset(1);
                let mut encoder = lzma_rust2::XzWriter::new(Vec::new(), options).unwrap();
                encoder.write_all(plain).unwrap();
                encoder.finish().unwrap()
            }
            Packing::Zstd => {
                // Two frames, as a compressor with many threads writes them.
                let half = plain.len() / 2;
                let level = ruzstd::encoding::CompressionLevel::Fastest;
                let mut frames = ruzstd::encoding::compress_to_vec(&plain[..half], level);
                frames.extend(ruzstd::encoding::compress_to_vec(&plain[half..], level));
                frames
            }
        }
    }

    #[test]
    fn a_tar_is_read_whatever_it_is_compressed_with() {
        let plain = tar(&[
            ("src/", ""),
            ("src/main.rs", "fn main() {}"),
            ("src/lib.rs", "pub fn lib() {}"),
            ("README", "read me"),
        ]);
        for packing in [
            Packing::None,
            Packing::Gzip,
            Packing::Bzip2,
            Packing::Xz,
            Packing::Zstd,
        ] {
            let dir = TestDir::new();
            // The name says nothing: the content tells what the file is.
            fs::write(dir.path().join("a.bin"), packed(packing, &plain)).unwrap();
            let root = opened(&dir, "a.bin");
            assert_eq!(names(&root), ["README", "src/"], "{packing:?}");
            let src = root.child(OsStr::new("src"));
            assert_eq!(names(&src), ["lib.rs", "main.rs"]);
            assert_eq!(content(&src, "main.rs").unwrap(), "fn main() {}");
            assert_eq!(content(&src, "lib.rs").unwrap(), "pub fn lib() {}");
            assert_eq!(content(&root, "README").unwrap(), "read me");
            let readme = &root.backend.list(&root.dir).unwrap()[0];
            let written = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
            assert_eq!(readme.modified, Some(written));
            assert_eq!(readme.mode, Some(0o644));
        }
    }

    #[test]
    fn a_member_that_names_a_place_outside_is_left_out() {
        let dir = TestDir::new();
        let plain = tar(&[
            ("../escaped", "out"),
            ("in/../../escaped", "out"),
            ("/rooted", "kept below the root"),
            ("fine", "in"),
        ]);
        fs::write(dir.path().join("a.tar"), plain).unwrap();
        let root = opened(&dir, "a.tar");
        assert_eq!(names(&root), ["fine", "rooted"]);
    }

    #[test]
    fn nothing_is_below_a_link_or_a_file() {
        let dir = TestDir::new();
        let plain = tar(&[
            ("way", "->/etc"),
            ("way/passwd", "through the link"),
            ("file", "a file"),
            ("file/below", "below a file"),
        ]);
        fs::write(dir.path().join("a.tar"), plain).unwrap();
        let root = opened(&dir, "a.tar");
        assert_eq!(names(&root), ["file", "way"]);
        let way = &root.backend.list(&root.dir).unwrap()[1];
        assert!(way.is_link && !way.is_dir);
        assert_eq!(
            root.backend.link_target(Path::new("/way")).unwrap(),
            Some(PathBuf::from("/etc"))
        );
        assert!(content(&root, "way").is_err());
        assert!(root.backend.list(Path::new("/way")).is_err());
    }

    #[test]
    fn a_link_in_a_zip_tells_what_it_points_to() {
        let dir = TestDir::new();
        zip(&dir.path().join("a.zip"), &[("to", "->docs/note.txt")]);
        let root = opened(&dir, "a.zip");
        assert_eq!(
            root.backend.link_target(Path::new("/to")).unwrap(),
            Some(PathBuf::from("docs/note.txt"))
        );
        assert_eq!(root.backend.link_target(Path::new("/")).ok(), None);
    }

    #[test]
    fn a_file_changed_on_the_disk_is_read_anew() {
        let dir = TestDir::new();
        let file = dir.path().join("a.zip");
        zip(&file, &[("one", "1")]);
        let root = opened(&dir, "a.zip");
        assert_eq!(names(&root), ["one"]);
        zip(&file, &[("two", "2"), ("three", "3")]);
        assert_eq!(names(&root), ["three", "two"]);
        assert_eq!(content(&root, "two").unwrap(), "2");
    }

    #[test]
    fn what_is_no_archive_says_so() {
        let dir = TestDir::new();
        fs::write(dir.path().join("notes.zip"), "just words").unwrap();
        let root = opened(&dir, "notes.zip");
        let err = root.backend.list(&root.dir).unwrap_err();
        assert_eq!(err.to_string(), "Not an archive that can be looked into");
    }

    #[test]
    fn a_copy_in_the_scratch_directory_goes_with_the_archive() {
        let held = scratch::file(OsStr::new("a.tar")).unwrap();
        fs::write(&held, tar(&[("file", "x")])).unwrap();
        let outside = Location::local(PathBuf::from("/somewhere"));
        let root = Archive::of_copy(&outside, OsStr::new("a.tar"), held.clone());
        assert_eq!(names(&root), ["file"]);
        assert_eq!(root.title(), "/somewhere/a.tar/");
        drop(root);
        assert!(!held.exists());
    }

    fn put(location: &Location, name: &str, content: &str) -> io::Result<()> {
        let path = location.dir.join(name);
        (location.backend).write(&path, &mut content.as_bytes(), &mut |_| Ok(()))
    }

    /// What the file on the disk holds now, read by an archive of its own.
    fn reopened(dir: &TestDir, name: &str) -> Location {
        opened(dir, name)
    }

    #[test]
    fn a_zip_takes_files_and_folders_and_keeps_the_rest_as_it_was() {
        let dir = TestDir::new();
        let file = dir.path().join("a.zip");
        zip(
            &file,
            &[
                ("mimetype", "first"),
                ("docs/old.txt", "old"),
                ("gone.txt", "x"),
            ],
        );
        let root = opened(&dir, "a.zip");
        let backend = &root.backend;

        put(&root, "new.txt", "new").unwrap();
        backend.make_dir(Path::new("/made")).unwrap();
        put(&root.child(OsStr::new("made")), "in.txt", "inside").unwrap();
        put(&root.child(OsStr::new("docs")), "old.txt", "newer").unwrap();
        backend.remove_file(Path::new("/gone.txt")).unwrap();
        backend
            .rename(Path::new("/docs"), Path::new("/papers"))
            .unwrap();
        assert_eq!(names(&root), ["made/", "mimetype", "new.txt", "papers/"]);

        let again = reopened(&dir, "a.zip");
        assert_eq!(names(&again), ["made/", "mimetype", "new.txt", "papers/"]);
        assert_eq!(content(&again, "new.txt").unwrap(), "new");
        assert_eq!(content(&again, "mimetype").unwrap(), "first");
        let papers = again.child(OsStr::new("papers"));
        assert_eq!(content(&papers, "old.txt").unwrap(), "newer");
        assert_eq!(
            content(&again.child(OsStr::new("made")), "in.txt").unwrap(),
            "inside"
        );
        // The member that was first is first still.
        let read = zip::ZipArchive::new(File::open(&file).unwrap()).unwrap();
        assert_eq!(read.name_for_index(0).unwrap().unwrap(), "mimetype");
        // Nothing is left beside the archive.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        assert!(backend.make_dir(Path::new("/made")).is_err());
        assert!(backend.remove_dir(Path::new("/papers")).is_err());
        assert!(put(&root, "made", "over a folder").is_err());
        assert!(put(&root.child(OsStr::new("nowhere")), "x", "x").is_err());
        backend.remove_file(Path::new("/made/in.txt")).unwrap();
        backend.remove_dir(Path::new("/made")).unwrap();
        assert_eq!(
            names(&reopened(&dir, "a.zip")),
            ["mimetype", "new.txt", "papers/"]
        );
    }

    #[test]
    fn a_tar_is_written_anew_compressed_as_it_was() {
        let plain = tar(&[
            ("./", ""),
            ("src/", ""),
            ("src/main.rs", "fn main() {}"),
            ("old", "old"),
        ]);
        for packing in [Packing::None, Packing::Gzip, Packing::Bzip2, Packing::Xz] {
            let dir = TestDir::new();
            let file = dir.path().join("a.tar");
            fs::write(&file, packed(packing, &plain)).unwrap();
            let root = opened(&dir, "a.tar");

            put(&root, "added.txt", "added").unwrap();
            root.backend.remove_file(Path::new("/old")).unwrap();
            root.backend
                .rename(Path::new("/src"), Path::new("/source"))
                .unwrap();
            root.backend.make_dir(Path::new("/empty")).unwrap();

            assert_eq!(Format::of(&file).unwrap(), Format::Tar(packing));
            let again = reopened(&dir, "a.tar");
            assert_eq!(
                names(&again),
                ["added.txt", "empty/", "source/"],
                "{packing:?}"
            );
            assert_eq!(content(&again, "added.txt").unwrap(), "added");
            let source = again.child(OsStr::new("source"));
            assert_eq!(content(&source, "main.rs").unwrap(), "fn main() {}");
            let main = &again.backend.list(&source.dir).unwrap()[0];
            let written = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
            assert_eq!(main.modified, Some(written));
        }
    }

    #[test]
    #[ignore = "runs unzip and tar of this machine"]
    fn the_tools_of_the_system_read_what_was_written() {
        let passes = |program: &str, arguments: &[&str], file: &Path| {
            let ran = std::process::Command::new(program)
                .args(arguments)
                .arg(file)
                .output()
                .unwrap();
            assert!(ran.status.success(), "{program}: {ran:?}");
            String::from_utf8_lossy(&ran.stdout).into_owned()
        };
        let dir = TestDir::new();
        let file = dir.path().join("a.zip");
        zip(&file, &[("kept/old.txt", "old")]);
        let root = opened(&dir, "a.zip");
        put(&root, "new.txt", &"new ".repeat(5000)).unwrap();
        root.backend.make_dir(Path::new("/made")).unwrap();
        (root.backend)
            .rename(Path::new("/kept"), Path::new("/moved"))
            .unwrap();
        let listed = passes("unzip", &["-t"], &file);
        assert!(listed.contains("moved/old.txt") && listed.contains("new.txt"));

        let plain = tar(&[
            ("kept/", ""),
            ("kept/old.txt", "old"),
            ("to", "->kept/old.txt"),
        ]);
        for (packing, flag) in [
            (Packing::None, "-tvf"),
            (Packing::Gzip, "-tvzf"),
            (Packing::Bzip2, "-tvjf"),
            (Packing::Xz, "-tvJf"),
        ] {
            let file = dir.path().join("a.tar");
            fs::write(&file, packed(packing, &plain)).unwrap();
            let root = opened(&dir, "a.tar");
            put(&root, "new.txt", &"new ".repeat(5000)).unwrap();
            root.backend.make_dir(Path::new("/made")).unwrap();
            (root.backend)
                .rename(Path::new("/kept"), Path::new("/moved"))
                .unwrap();
            let listed = passes("tar", &[flag], &file);
            for line in ["moved/old.txt", "new.txt", "made/", "to -> kept/old.txt"] {
                assert!(listed.contains(line), "{packing:?}: {line} in {listed}");
            }
        }
    }

    #[test]
    fn changes_held_back_are_written_at_once_when_they_settle() {
        let dir = TestDir::new();
        let file = dir.path().join("a.zip");
        zip(&file, &[("one", "1")]);
        let before = fs::read(&file).unwrap();
        let root = opened(&dir, "a.zip");

        root.backend.hold();
        put(&root, "two", "2").unwrap();
        put(&root, "two", "2, again").unwrap();
        let earlier = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        (root.backend)
            .set_attributes(Path::new("/two"), Some(earlier), Some(0o4755))
            .unwrap();
        root.backend.remove_file(Path::new("/one")).unwrap();
        // The listing has the changes, the file on the disk does not yet.
        assert_eq!(names(&root), ["two"]);
        assert_eq!(content(&root, "two").unwrap(), "2, again");
        assert_eq!(fs::read(&file).unwrap(), before);

        root.backend.settle().unwrap();
        let again = reopened(&dir, "a.zip");
        assert_eq!(names(&again), ["two"]);
        let two = &again.backend.list(&again.dir).unwrap()[0];
        assert_eq!(two.mode, Some(0o755));
        // A zip keeps the time to two seconds.
        assert_eq!(two.modified, Some(earlier));
    }

    #[test]
    fn an_archive_changed_by_another_program_is_not_written_over() {
        let dir = TestDir::new();
        let file = dir.path().join("a.zip");
        zip(&file, &[("one", "1")]);
        let root = opened(&dir, "a.zip");
        root.backend.hold();
        put(&root, "mine", "mine").unwrap();
        zip(&file, &[("theirs", "theirs"), ("more", "more")]);
        assert!(root.backend.settle().is_err());
        assert_eq!(names(&root), ["more", "theirs"]);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn what_cannot_be_written_anew_says_so_and_stays_as_it_is() {
        let dir = TestDir::new();
        let plain = tar(&[("file", "x")]);
        fs::write(dir.path().join("a.tar.zst"), packed(Packing::Zstd, &plain)).unwrap();
        let root = opened(&dir, "a.tar.zst");
        let err = put(&root, "new", "new").unwrap_err();
        assert_eq!(
            err.to_string(),
            "A tar with zstd around it can only be read"
        );
        assert!(root.backend.remove_file(Path::new("/file")).is_err());
        assert_eq!(names(&root), ["file"]);

        // Writing this one anew would lose the member that is not shown.
        let plain = tar(&[("../escaped", "out"), ("fine", "in")]);
        fs::write(dir.path().join("a.tar"), &plain).unwrap();
        let root = opened(&dir, "a.tar");
        assert!(root.backend.remove_file(Path::new("/fine")).is_err());
        assert_eq!(fs::read(dir.path().join("a.tar")).unwrap(), plain);

        let held = scratch::file(OsStr::new("a.zip")).unwrap();
        zip(&held, &[("file", "x")]);
        let outside = Location::local(PathBuf::from("/somewhere"));
        let copy = Archive::of_copy(&outside, OsStr::new("a.zip"), held);
        assert_eq!(put(&copy, "new", "new").unwrap_err().to_string(), A_COPY);
        assert!(copy.backend.make_dir(Path::new("/made")).is_err());
    }

    #[test]
    fn a_hard_link_in_a_tar_has_the_content_of_what_it_names() {
        let mut builder = tar::Builder::new(Cursor::new(Vec::new()));
        let mut header = tar::Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o644);
        builder
            .append_data(&mut header, "first", &b"same"[..])
            .unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Link);
        header.set_size(0);
        builder.append_link(&mut header, "second", "first").unwrap();
        let dir = TestDir::new();
        fs::write(
            dir.path().join("a.tar"),
            builder.into_inner().unwrap().into_inner(),
        )
        .unwrap();
        let root = opened(&dir, "a.tar");
        assert_eq!(content(&root, "second").unwrap(), "same");
        assert_eq!(root.backend.list(&root.dir).unwrap()[1].size, 4);
    }
}
