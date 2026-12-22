//! What a pane lists and the file operations act on: a tree of directories behind a
//! [`Backend`]. The local disk is one backend, an FTP server another and an archive a
//! third; what lists and copies does not know which one it talks to.

pub mod archive;
pub mod ftp;
pub mod local;
pub mod sftp;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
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
    /// A file with a permission to run it.
    pub executable: bool,
    /// Without the permission to write that would let the user change it. False where
    /// the backend cannot tell.
    pub protected: bool,
    /// The permission bits, as `0o644`, where the backend knows them.
    pub mode: Option<u32>,
    /// The MIME type, where the listing is one for a pane and more than the name was
    /// asked for it: the file's content. None where the name is all there is to go by.
    pub kind: Option<Arc<str>>,
}

impl Entry {
    /// By the name, as on Unix: it starts with a dot.
    pub fn is_hidden(&self) -> bool {
        self.name.as_encoded_bytes().first() == Some(&b'.')
    }
}

/// The permission bits as a listing writes them: `rw-r--r--` for `0o644`. The bits
/// above the nine, as setuid, are not shown.
pub fn mode_text(mode: u32) -> String {
    "rwxrwxrwx"
        .chars()
        .enumerate()
        .map(|(place, letter)| {
            if mode & (0o400 >> place) != 0 {
                letter
            } else {
                '-'
            }
        })
        .collect()
}

/// The permission bits typed as octal digits, `644` or `0755`, also with the bits
/// above the nine: `2775`.
pub fn typed_mode(typed: &str) -> Option<u32> {
    let digits = typed.trim();
    let octal =
        (3..=4).contains(&digits.len()) && digits.bytes().all(|digit| digit.is_ascii_digit());
    u32::from_str_radix(digits, 8).ok().filter(|_| octal)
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

    /// Whether a file is at that path. Asked where a listing alone must not be
    /// trusted: a server may leave names out of one, as many do with a leading dot.
    fn has_file(&self, path: &Path) -> io::Result<bool>;

    fn make_dir(&self, path: &Path) -> io::Result<()>;

    /// Sets the permission bits of a file or a directory, as `0o644`.
    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()>;

    /// Gives a file just written the time and the permission bits of its original. A
    /// backend that cannot keep them does nothing.
    fn set_attributes(
        &self,
        _path: &Path,
        _modified: Option<SystemTime>,
        _mode: Option<u32>,
    ) -> io::Result<()> {
        Ok(())
    }

    /// Whether the times and the permission bits of its listings are the files' own,
    /// to the second: a copy that comes out of it gets them.
    fn keeps_attributes(&self) -> bool {
        false
    }

    /// Before work of many steps, as a copy: a backend that writes its file anew for
    /// every change may hold the changes back until [`Backend::settle`], which
    /// follows whatever becomes of the work, and says so by true. Its listings show
    /// the changes at once, but only `settle` tells whether they were kept.
    fn hold(&self) -> bool {
        false
    }

    /// Writes what was held back since [`Backend::hold`].
    fn settle(&self) -> io::Result<()> {
        Ok(())
    }

    /// Removes a file, or a link without what it points to.
    fn remove_file(&self, path: &Path) -> io::Result<()>;

    /// Removes a directory that is empty.
    fn remove_dir(&self, path: &Path) -> io::Result<()>;

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// The same place through a connection of its own, for work that is to go on beside
    /// what the panes ask for. None for a backend that does both at once as it is.
    fn apart(&self) -> Option<Arc<dyn Backend>> {
        None
    }

    /// Where leaving the root of this tree leads, and the name the tree has there:
    /// for a tree that is a file in another one, as an archive is.
    fn outside(&self) -> Option<(Location, OsString)> {
        None
    }

    /// What the link at `path` points to, from a backend that knows its links by
    /// that alone and cannot send one as the file it leads to.
    fn link_target(&self, _path: &Path) -> io::Result<Option<PathBuf>> {
        Ok(None)
    }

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

    /// Whether [`Location::up`] leads anywhere.
    pub fn has_parent(&self) -> bool {
        self.dir.parent().is_some() || self.backend.outside().is_some()
    }

    /// The directory above, with the name this one has there. Above the root of a
    /// tree that is a file in another one is the directory the file is in.
    pub fn up(&self) -> Option<(Self, Option<OsString>)> {
        match self.dir.parent() {
            Some(above) => Some((
                self.at(above.to_owned()),
                self.dir.file_name().map(OsString::from),
            )),
            None => (self.backend.outside()).map(|(above, name)| (above, Some(name))),
        }
    }

    pub fn child(&self, name: &OsStr) -> Self {
        self.at(self.dir.join(name))
    }

    /// Makes an empty file of that name here, for the editor to open. A file that is
    /// there is left as it is: it is looked for first, as writing would replace the
    /// file's content with nothing.
    pub fn make_file(&self, name: &OsStr) -> io::Result<()> {
        let path = self.dir.join(name);
        let listed = self.backend.list(&self.dir)?;
        match listed.iter().find(|entry| entry.name == name) {
            Some(entry) if entry.is_dir => {
                Err(io::Error::other(format!("{} is a folder", name.display())))
            }
            Some(_) => Ok(()),
            None if self.backend.has_file(&path)? => Ok(()),
            None => self.backend.write(&path, &mut io::empty(), &mut |_| Ok(())),
        }
    }

    /// The directory a path typed by the user names: one from the root, or one from
    /// this directory. On the local disk `~` is the home directory. `.` and `..` are
    /// worked out from the text, as a shell does, and not asked of the disk.
    pub fn typed(&self, typed: &str) -> Option<Self> {
        if typed.is_empty() {
            return None;
        }
        let mut path = PathBuf::from(typed);
        if self.is_local()
            && let Ok(below_home) = path.strip_prefix("~")
        {
            path = std::env::home_dir()?.join(below_home);
        }
        let mut dir = PathBuf::new();
        for component in self.dir.join(path).components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    dir.pop();
                }
                named => dir.push(named),
            }
        }
        Some(self.at(dir))
    }

    /// The directory through a connection of its own: see [`Backend::apart`].
    pub fn apart(&self) -> Self {
        Self {
            backend: (self.backend.apart()).unwrap_or_else(|| Arc::clone(&self.backend)),
            dir: self.dir.clone(),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(from: &str, typed: &str) -> Option<PathBuf> {
        Location::local(from.into())
            .typed(typed)
            .map(|location| location.dir)
    }

    #[test]
    fn a_typed_path_is_from_the_root_or_from_the_folder_shown() {
        let at = |path: &str| Some(PathBuf::from(path));
        assert_eq!(typed("/home/user", "/etc/ssh"), at("/etc/ssh"));
        assert_eq!(
            typed("/home/user", "docs/letters/"),
            at("/home/user/docs/letters")
        );
        assert_eq!(typed("/home/user", "../other/./x"), at("/home/other/x"));
        assert_eq!(typed("/home/user", "../../../.."), at("/"));
        assert_eq!(typed("/home/user", ""), None);
    }

    #[test]
    fn a_new_file_is_empty_and_one_that_is_there_keeps_its_content() {
        let dir = crate::testdir::TestDir::new();
        let here = Location::local(dir.path().to_owned());
        std::fs::write(dir.path().join("kept.txt"), b"content").unwrap();
        std::fs::create_dir(dir.path().join("docs")).unwrap();

        here.make_file(OsStr::new("new.txt")).unwrap();
        assert_eq!(std::fs::read(dir.path().join("new.txt")).unwrap(), b"");
        here.make_file(OsStr::new("kept.txt")).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("kept.txt")).unwrap(),
            b"content"
        );
        assert!(here.make_file(OsStr::new("docs")).is_err());
    }

    #[test]
    fn permission_bits_are_written_and_read_as_a_listing_and_as_digits() {
        assert_eq!(mode_text(0o644), "rw-r--r--");
        assert_eq!(mode_text(0o4750), "rwxr-x---");
        assert_eq!(typed_mode("644"), Some(0o644));
        assert_eq!(typed_mode(" 0755 "), Some(0o755));
        assert_eq!(typed_mode("2775"), Some(0o2775));
        for wrong in ["", "64", "888", "rwx", "+644", "07777", "-644"] {
            assert_eq!(typed_mode(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_tilde_is_the_home_folder_on_the_local_disk_only() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(typed("/etc", "~"), Some(home.clone()));
        assert_eq!(typed("/etc", "~/docs"), Some(home.join("docs")));
        assert_eq!(typed("/etc", "~user"), Some(PathBuf::from("/etc/~user")));

        let server = ftp::fake::FakeServer::start();
        let remote = Location {
            backend: Arc::new(server.connect()),
            dir: PathBuf::from("/pub"),
        };
        assert_eq!(
            remote.typed("~/docs").unwrap().dir,
            PathBuf::from("/pub/~/docs")
        );
    }
}
