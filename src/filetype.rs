//! What Files would show a file as: its type by the desktop's MIME database, and the
//! picture the desktop's icon theme has for that type.
//!
//! The database and the theme are read once, when the app starts, and belong to the
//! whole process: a pane's listing asks from its own thread what a file's content
//! says, and the pane asks for pictures while it draws. Looking into files is for that
//! listing alone; a search or a copy lists through the backend and reads nothing. Where they were not read, as in a test,
//! nothing is told, and a pane draws the app's own two pictures.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use iced::widget::image::Handle;

use crate::fs::{Entry, Location};
use crate::icontheme::{self, IconTheme};
use crate::mime::{self, Types};
use crate::spawn;

/// The theme of a desktop that does not say which it uses.
const DEFAULT_THEME: &str = "Adwaita";

pub struct Desktop {
    types: Types,
    theme: IconTheme,
    /// By type; None for a type the theme has no picture of.
    pictures: Mutex<HashMap<Arc<str>, Option<Handle>>>,
}

impl Desktop {
    /// `data` are the directories that hold `mime` and `icons`, the user's own first.
    pub fn at(data: &[PathBuf], theme: &str) -> Self {
        let within =
            |name: &str| -> Vec<PathBuf> { data.iter().map(|dir| dir.join(name)).collect() };
        Self {
            types: Types::load(&within("mime")),
            theme: IconTheme::load(&within("icons"), theme),
            pictures: Mutex::default(),
        }
    }

    fn of_user() -> Self {
        let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        let home = std::env::home_dir();
        let own = set("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(|home| home.join(".local/share")));
        let shared = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let data: Vec<PathBuf> = own
            .into_iter()
            .chain(std::env::split_paths(&shared))
            .collect();
        Self::at(&data, &theme_name())
    }

    fn picture(&self, mime: Arc<str>) -> Option<Handle> {
        let mut pictures = self.pictures.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = pictures.get(&mime) {
            return known.clone();
        }
        // A type the theme knows nothing of looks as a file of no known type does.
        let file = [&*mime, mime::UNKNOWN]
            .iter()
            .find_map(|mime| self.theme.find(&self.types.icon_names(mime)));
        let picture = file
            .and_then(|file| icontheme::read(&file))
            .map(|picture| Handle::from_rgba(picture.width, picture.height, picture.rgba));
        pictures.insert(mime, picture.clone());
        picture
    }
}

/// The icon theme GNOME is set to. Asked of `gsettings`, which the desktops that
/// follow GNOME's settings have.
fn theme_name() -> String {
    let mut ask = Command::new("gsettings");
    ask.args(["get", "org.gnome.desktop.interface", "icon-theme"]);
    let said = spawn::checked(ask).unwrap_or_default();
    let name = String::from_utf8_lossy(&said)
        .trim()
        .trim_matches('\'')
        .to_owned();
    // A name is a directory's name, and a theme is looked for under it.
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        DEFAULT_THEME.to_owned()
    } else {
        name
    }
}

static DESKTOP: OnceLock<Desktop> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static HERE: std::cell::Cell<Option<&'static Desktop>> = const { std::cell::Cell::new(None) };
}

/// Reads the user's MIME database and icon theme, for the rest of the run.
pub fn follow_desktop() {
    DESKTOP.get_or_init(Desktop::of_user);
}

/// For the tests of this thread only: a test never sees the user's desktop.
#[cfg(test)]
pub fn follow_here(desktop: Desktop) {
    HERE.set(Some(Box::leak(Box::new(desktop))));
}

fn desktop() -> Option<&'static Desktop> {
    #[cfg(test)]
    return HERE.get();
    #[cfg(not(test))]
    DESKTOP.get()
}

/// What a pane shows of a place: the backend's listing, and for files on the local disk
/// whose names do not settle their type, what their content says. Blocks.
pub fn listing(location: &Location) -> io::Result<Vec<Entry>> {
    let mut entries = location.backend.list(&location.dir)?;
    if desktop().is_some() && location.is_local() {
        for entry in entries.iter_mut().filter(|entry| !entry.is_dir) {
            let Some(path) = location.backend.local_path(&location.dir.join(&entry.name)) else {
                continue;
            };
            // Of what a link points to, as the listing is.
            if let Ok(metadata) = fs::metadata(&path) {
                entry.kind = told_by_content(&entry.name, &path, &metadata);
            }
        }
    }
    Ok(entries)
}

/// The type of a file on the local disk where its name does not settle it: what its
/// first bytes say, or what kind of thing it is when it is no file. `metadata` is of
/// what a link points to. None where the name is enough, and for a folder.
fn told_by_content(name: &OsStr, path: &Path, metadata: &fs::Metadata) -> Option<Arc<str>> {
    let desktop = desktop()?;
    let kind = metadata.file_type();
    if !kind.is_file() {
        let special = [
            (kind.is_fifo(), "inode/fifo"),
            (kind.is_socket(), "inode/socket"),
            (kind.is_char_device(), "inode/chardevice"),
            (kind.is_block_device(), "inode/blockdevice"),
        ];
        let told = special.iter().find(|(is, _)| *is);
        return told.map(|(_, mime)| Arc::from(*mime));
    }
    // Not looked into, as in GIO: some files that claim no size are no files to read.
    if metadata.len() == 0 {
        return Some(mime::EMPTY.into());
    }
    let name = name.to_string_lossy();
    if desktop.types.by_name(&name).len() == 1 {
        return None;
    }
    let mut head = Vec::with_capacity(mime::HEAD);
    let file = File::open(path).ok()?;
    file.take(mime::HEAD as u64).read_to_end(&mut head).ok()?;
    Some(desktop.types.of(&name, &head))
}

/// The theme's picture for a row of the list; the row above the entries, which leads
/// to the parent, is a folder's. None where the app is to draw its own.
pub fn picture(entry: Option<&Entry>) -> Option<Handle> {
    let desktop = desktop()?;
    let mime = match entry {
        Some(entry) if !entry.is_dir => match &entry.kind {
            Some(kind) => Arc::clone(kind),
            None => desktop.types.of(&entry.name.to_string_lossy(), &[]),
        },
        _ => mime::DIRECTORY.into(),
    };
    desktop.picture(mime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{Backend, local::Local};
    use crate::testdir::TestDir;

    fn desktop(dir: &TestDir) -> Desktop {
        crate::mime::tests::database(dir);
        crate::icontheme::tests::themes(dir);
        Desktop::at(&[dir.path().to_owned()], "Bright")
    }

    fn kinds(dir: &Path) -> Vec<(String, Option<String>)> {
        let mut entries = listing(&Location::local(dir.to_owned())).unwrap();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries
            .into_iter()
            .map(|entry| {
                let name = entry.name.to_string_lossy().into_owned();
                (name, entry.kind.map(|kind| kind.to_string()))
            })
            .collect()
    }

    #[test]
    fn a_listing_looks_into_the_files_whose_names_do_not_tell() {
        let (dir, files) = (TestDir::new(), TestDir::new());
        let at = |name: &str| files.path().join(name);
        fs::write(at("archive"), b"PK\x03\x04more").unwrap();
        fs::write(at("empty.zip"), b"").unwrap();
        fs::write(at("notes"), b"Dear all,\n").unwrap();
        fs::write(at("photos.zip"), b"not looked at").unwrap();
        fs::write(at("view.m"), b"#import <Cocoa.h>").unwrap();
        fs::create_dir(at("sub")).unwrap();
        std::os::unix::fs::symlink(at("archive"), at("to-archive")).unwrap();
        std::os::unix::fs::symlink(at("gone"), at("broken")).unwrap();
        let made = Command::new("mkfifo").arg(at("pipe")).status();
        assert!(made.is_ok_and(|status| status.success()));

        // Without a desktop nothing is looked into.
        assert!(kinds(files.path()).iter().all(|(_, kind)| kind.is_none()));

        follow_here(desktop(&dir));
        let told = |kind: &str| Some(kind.to_owned());
        assert_eq!(
            kinds(files.path()),
            [
                ("archive".to_owned(), told("application/zip")),
                ("broken".to_owned(), None),
                ("empty.zip".to_owned(), told(mime::EMPTY)),
                ("notes".to_owned(), told(mime::TEXT)),
                ("photos.zip".to_owned(), None),
                // Opening it would wait for a writer.
                ("pipe".to_owned(), told("inode/fifo")),
                ("sub".to_owned(), None),
                ("to-archive".to_owned(), told("application/zip")),
                ("view.m".to_owned(), told("text/x-objcsrc")),
            ]
        );
    }

    #[test]
    fn a_listing_that_is_not_for_a_pane_reads_no_file() {
        let (dir, files) = (TestDir::new(), TestDir::new());
        fs::write(files.path().join("archive"), b"PK\x03\x04").unwrap();
        follow_here(desktop(&dir));
        let entries = Local.list(files.path()).unwrap();
        assert_eq!(entries[0].kind, None);
    }

    #[test]
    fn a_row_gets_the_picture_the_theme_has_for_its_type() {
        let dir = TestDir::new();
        let entry = |name: &str, is_dir: bool, kind: Option<&str>| Entry {
            name: name.into(),
            is_dir,
            is_link: false,
            size: 1,
            modified: None,
            executable: false,
            protected: false,
            mode: None,
            kind: kind.map(Arc::from),
        };
        assert!(picture(Some(&entry("a.zip", false, None))).is_none());

        follow_here(desktop(&dir));
        let archive = picture(Some(&entry("a.zip", false, None))).unwrap();
        // The same picture, read once.
        assert_eq!(
            picture(Some(&entry("b.ZIP", false, None))),
            Some(archive.clone())
        );
        assert_eq!(
            picture(Some(&entry("download", false, Some("application/zip")))),
            Some(archive.clone())
        );
        let folder = picture(Some(&entry("a.zip", true, None))).unwrap();
        assert_ne!(folder, archive);
        assert_eq!(picture(None), Some(folder));
        // The theme has nothing for text, nor for a file of no known type.
        assert_eq!(picture(Some(&entry("notes.txt", false, None))), None);
        assert_eq!(picture(Some(&entry("notes", false, None))), None);
    }
}
