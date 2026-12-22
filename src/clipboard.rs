//! Files on the clipboard. The clipboard this app can reach holds text, so what is
//! copied goes there as paths, one to a line: that is also what Files puts there
//! beside its own format, so files copied in Files can be pasted here. The other way
//! does not work: Files pastes only what is in its own format.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use crate::fs::{Backend, Entry, Location, local::Local};

/// What goes to the clipboard for these entries of a folder.
pub fn text_of(location: &Location, entries: &[Entry]) -> String {
    let lines: Vec<String> = entries
        .iter()
        .map(|entry| location.child(&entry.name).title())
        .collect();
    lines.join("\n")
}

/// The paths a text of the clipboard names: each line a path from the root, or a
/// `file://` address. A text with any other line names none: it is just text.
pub fn paths_in(text: &str) -> Vec<PathBuf> {
    let path = |line: &str| match line.strip_prefix("file://") {
        Some(address) => unescaped(address),
        None => Some(PathBuf::from(line)),
    };
    let paths: Option<Vec<PathBuf>> = text
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty())
        .map(|line| path(line).filter(|path| path.is_absolute()))
        .collect();
    paths.unwrap_or_default()
}

/// A path out of an address, where `%20` stands for a space.
fn unescaped(address: &str) -> Option<PathBuf> {
    let mut bytes = Vec::new();
    let mut rest = address.as_bytes();
    while let [first, more @ ..] = rest {
        match (first, more) {
            (b'%', [high, low, after @ ..]) => {
                let digits = [*high, *low];
                let code = std::str::from_utf8(&digits).ok()?;
                bytes.push(u8::from_str_radix(code, 16).ok()?);
                rest = after;
            }
            (b'%', _) => return None,
            _ => {
                bytes.push(*first);
                rest = more;
            }
        }
    }
    Some(OsString::from_vec(bytes).into())
}

/// The entries of the local disk at these paths, with their folder. Those that are
/// in the folder of the first one: a paste copies out of one folder. Blocks.
pub fn found(paths: &[PathBuf]) -> io::Result<(Location, Vec<Entry>)> {
    let nothing = || io::Error::other("Nothing to paste");
    let folder = paths
        .first()
        .and_then(|path| path.parent())
        .ok_or_else(nothing)?;
    let named = |entry: &Entry| paths.iter().any(|path| *path == folder.join(&entry.name));
    let mut entries = Local.list(folder)?;
    entries.retain(named);
    if entries.is_empty() {
        return Err(nothing());
    }
    Ok((Location::local(folder.to_owned()), entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn lines_of_paths_and_addresses_name_files() {
        let paths = paths_in("/home/u/a.txt\nfile:///home/u/with%20space.txt\r\n");
        assert_eq!(
            paths,
            ["/home/u/a.txt", "/home/u/with space.txt"].map(PathBuf::from)
        );
        assert!(paths_in("some words\n/home/u/a.txt").is_empty());
        assert!(paths_in("relative/path").is_empty());
        assert!(paths_in("file:///bad%zz").is_empty());
        assert!(paths_in("").is_empty());
    }

    #[test]
    fn what_was_copied_is_found_again_in_its_folder() {
        let dir = TestDir::new();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        std::fs::write(dir.path().join("b.txt"), "b").unwrap();
        std::fs::write(dir.path().join("c.txt"), "c").unwrap();
        let location = Location::local(dir.path().to_owned());
        let mut entries = Local.list(dir.path()).unwrap();
        entries.retain(|entry| entry.name != "b.txt");

        let text = text_of(&location, &entries);
        let (folder, mut found) = found(&paths_in(&text)).unwrap();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(folder.dir, dir.path());
        let names: Vec<_> = found.iter().map(|entry| entry.name.clone()).collect();
        assert_eq!(names, ["a.txt", "c.txt"]);

        let gone = [dir.path().join("gone.txt")];
        assert_eq!(
            super::found(&gone).unwrap_err().to_string(),
            "Nothing to paste"
        );
    }
}
