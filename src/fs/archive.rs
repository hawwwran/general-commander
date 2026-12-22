//! An archive shown as a folder: a zip, or a tar with nothing, gzip, bzip2, xz or zstd
//! around it. The archive is a file on the local disk. What it holds is read once into a
//! tree of members, and read again when the file is another than it was.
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
    const ENDINGS: [&str; 11] = [
        ".zip", ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tbz", ".tar.xz", ".txz",
        ".tar.zst", ".tzst",
    ];
    let name = name.to_string_lossy().to_lowercase();
    ENDINGS
        .iter()
        .any(|ending| name.len() > ending.len() && name.ends_with(ending))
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
    /// A folder the archive has no member for: paths of others go through it.
    Bare,
}

/// The members by their paths from the root of the archive. A path sorts before all
/// below it and those sort together, so a folder's content is one run of the map.
#[derive(Debug, Default)]
struct Members(BTreeMap<PathBuf, Member>);

impl Members {
    /// Takes the member in, with the folders its path goes through. False where the
    /// path goes through something that is not a folder, or the member would take
    /// the place of a folder or a folder that of a file: such a member is left out.
    fn put(&mut self, path: PathBuf, member: Member) -> bool {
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
            self.0.entry(above.to_owned()).or_insert(Member {
                kind: Kind::Dir,
                size: 0,
                modified: None,
                mode: None,
                origin: Origin::Bare,
            });
        }
        self.0.insert(path, member);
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
}

impl Drop for Loaded {
    fn drop(&mut self) {
        if let Some(unpacked) = &self.unpacked {
            scratch::discard(unpacked);
        }
    }
}

/// Where a member's content is read from, found while the archive is held and read
/// after it is let go: a long copy does not keep the pane from listing.
enum Source {
    Zip(File, usize),
    /// So many bytes of the file from that place on.
    Span(File, u64, u64),
    Tar(File, Packing, usize),
}

#[derive(Debug)]
pub struct Archive {
    file: PathBuf,
    /// The folder the archive is in.
    outside: Location,
    name: OsString,
    /// The file is a copy in the scratch directory of an archive that is somewhere
    /// else, and goes with the last use of it.
    copy: bool,
    loaded: Mutex<Option<Loaded>>,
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
                loaded: Mutex::new(None),
            }),
            dir: PathBuf::from("/"),
        }
    }

    /// Does `work` on what the archive holds, read anew where the file changed.
    fn with<T>(&self, work: impl FnOnce(&mut Loaded) -> io::Result<T>) -> io::Result<T> {
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        let stamp = Stamp::of(&fs::metadata(&self.file)?);
        if loaded.as_ref().is_none_or(|loaded| loaded.stamp != stamp) {
            *loaded = None;
            let format = Format::of(&self.file)?;
            let members = match format {
                Format::Zip => zipped::index(&self.file)?,
                Format::Tar(packing) => tarred::index(&self.file, packing)?,
            };
            *loaded = Some(Loaded {
                stamp,
                format,
                members,
                unpacked: None,
            });
        }
        match loaded.as_mut() {
            Some(loaded) => work(loaded),
            None => Err(io::Error::other("The archive was not read")),
        }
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

fn fixed() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "An archive can only be read")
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

    fn write(&self, _path: &Path, _source: &mut dyn Read, _progress: Progress) -> io::Result<()> {
        Err(fixed())
    }

    fn has_file(&self, path: &Path) -> io::Result<bool> {
        let path = inside(path)?;
        self.with(|loaded| {
            let found = loaded.members.get(&path);
            Ok(found.is_some_and(|member| member.kind != Kind::Dir))
        })
    }

    fn make_dir(&self, _path: &Path) -> io::Result<()> {
        Err(fixed())
    }

    fn set_mode(&self, _path: &Path, _mode: u32) -> io::Result<()> {
        Err(fixed())
    }

    fn remove_file(&self, _path: &Path) -> io::Result<()> {
        Err(fixed())
    }

    fn remove_dir(&self, _path: &Path) -> io::Result<()> {
        Err(fixed())
    }

    fn rename(&self, _from: &Path, _to: &Path) -> io::Result<()> {
        Err(fixed())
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
