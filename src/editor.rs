//! F4: the file in an editor outside the app. Which one: the `editor` line of the config
//! file, else `$VISUAL`, else the application the desktop opens plain text with.
//!
//! `$EDITOR` is left out on purpose: it usually names a terminal editor, and the app has
//! no terminal to give it.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use crate::config;
use crate::host;
use crate::spawn;

/// Returns once the editor is started; it is not waited for.
pub fn open(path: &Path) -> io::Result<()> {
    if let Some(words) = chosen() {
        let mut words = words.split_whitespace();
        let Some(program) = words.next() else {
            return Err(io::Error::other("The editor that is set is empty"));
        };
        let mut command = host::command(program);
        command.args(words).arg(host::named(path));
        return spawn::detached(command);
    }
    let desktop_file = default_text_editor()?;
    let mut command = host::command("gio");
    command
        .arg("launch")
        .arg(desktop_file)
        .arg(host::named(path));
    spawn::checked(command).map(drop)
}

fn chosen() -> Option<String> {
    config::value("editor").or_else(|| {
        std::env::var("VISUAL")
            .ok()
            .filter(|visual| !visual.trim().is_empty())
    })
}

/// The desktop file of the application for `text/plain`.
fn default_text_editor() -> io::Result<PathBuf> {
    let mut query = host::command("xdg-mime");
    query.args(["query", "default", "text/plain"]);
    let answer = spawn::checked(query)?;
    let id = String::from_utf8_lossy(&answer).trim().to_owned();
    if id.is_empty() {
        return Err(io::Error::other(
            "The desktop has no application for plain text",
        ));
    }
    desktop_file(&id, &application_dirs())
        .ok_or_else(|| io::Error::other(format!("{id} is not among the installed applications")))
}

/// Where desktop files are, the user's own first, as the desktop looks them up.
fn application_dirs() -> Vec<PathBuf> {
    let home = host::env("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(std::env::home_dir()?.join(".local/share")));
    let shared =
        host::env("XDG_DATA_DIRS").unwrap_or_else(|| OsString::from("/usr/local/share:/usr/share"));
    home.into_iter()
        .chain(std::env::split_paths(&shared))
        .map(|dir| dir.join("applications"))
        .collect()
}

/// The file as the desktop names it, which is what `gio launch` on it is given.
fn desktop_file(id: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(id))
        .find(|file| host::seen(file).is_file())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn the_first_directory_that_has_the_desktop_file_wins() {
        let (own, shared) = (TestDir::new(), TestDir::new());
        fs::write(shared.path().join("org.example.Editor.desktop"), "").unwrap();
        let dirs = [own.path().to_owned(), shared.path().to_owned()];
        assert_eq!(
            desktop_file("org.example.Editor.desktop", &dirs),
            Some(shared.path().join("org.example.Editor.desktop"))
        );
        fs::write(own.path().join("org.example.Editor.desktop"), "").unwrap();
        assert_eq!(
            desktop_file("org.example.Editor.desktop", &dirs),
            Some(own.path().join("org.example.Editor.desktop"))
        );
        assert_eq!(desktop_file("org.example.Other.desktop", &dirs), None);
    }
}
