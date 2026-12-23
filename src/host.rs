//! The desktop the app runs on, as seen from a Flatpak.
//!
//! Installed as a Flatpak the app is in a sandbox. The user's files are where they
//! always are, but `/usr` and `/etc` are the runtime's, with the system's own under
//! `/run/host`, and a program started in the sandbox would run on the runtime's
//! libraries, without the desktop's tools. So what belongs to the desktop goes through
//! here: its programs are started on it (`flatpak-spawn --host`), and its folders are
//! read where the sandbox shows them. Outside a Flatpak all of this does nothing.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Where the sandbox shows the system's `/usr` and `/etc`.
const HOST_ROOT: &str = "/run/host";
/// What the system's Flatpak apps put on the desktop, their launchers among it, and
/// where the sandbox shows that: the rest of `/var` is not the system's.
const EXPORTS: (&str, &str) = ("/var/lib/flatpak/exports/share", "/run/host/share");

fn in_sandbox() -> bool {
    static IN_SANDBOX: OnceLock<bool> = OnceLock::new();
    *IN_SANDBOX.get_or_init(|| Path::new("/.flatpak-info").exists())
}

/// A command for a program of the desktop: one of its tools, or what the user runs.
/// Arguments that are paths must be as the desktop names them: see [`named`].
pub fn command(program: impl AsRef<OsStr>) -> Command {
    command_for(program.as_ref(), None, in_sandbox())
}

/// The same, for a program that is to run in that folder.
pub fn command_in(program: impl AsRef<OsStr>, dir: &Path) -> Command {
    command_for(program.as_ref(), Some(dir), in_sandbox())
}

fn command_for(program: &OsStr, dir: Option<&Path>, sandboxed: bool) -> Command {
    if !sandboxed {
        let mut command = Command::new(program);
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
        return command;
    }
    let mut command = Command::new("flatpak-spawn");
    command.arg("--host");
    if let Some(dir) = dir {
        let mut option = OsString::from("--directory=");
        option.push(named_for(dir, true));
        command.arg(option);
    }
    // What follows is the program and its arguments, also where its name starts
    // with a dash.
    command.arg("--").arg(program);
    command
}

/// A variable of the desktop's environment. The sandbox has its own `XDG_DATA_DIRS`
/// and the like, which say where the runtime keeps things.
pub fn env(name: &str) -> Option<OsString> {
    let set = |value: OsString| (!value.is_empty()).then_some(value);
    if !in_sandbox() {
        return std::env::var_os(name).and_then(set);
    }
    let asked = command("printenv")
        .arg(name)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let mut value = asked.stdout;
    if value.last() == Some(&b'\n') {
        value.pop();
    }
    set(OsString::from_vec(value))
}

/// Where the app reads a file the desktop has at `path`.
pub fn seen(path: &Path) -> PathBuf {
    seen_for(path, in_sandbox())
}

fn seen_for(path: &Path, sandboxed: bool) -> PathBuf {
    if !sandboxed {
        return path.to_owned();
    }
    if let Ok(below) = path.strip_prefix(EXPORTS.0) {
        return Path::new(EXPORTS.1).join(below);
    }
    let moved = ["/usr", "/etc"].iter().any(|root| path.starts_with(root));
    match path.strip_prefix("/") {
        Ok(below_root) if moved => Path::new(HOST_ROOT).join(below_root),
        _ => path.to_owned(),
    }
}

/// What the desktop calls the file the app reads at `path`: the other way round of
/// [`seen`], for a path handed to one of the desktop's programs.
pub fn named(path: &Path) -> PathBuf {
    named_for(path, in_sandbox())
}

fn named_for(path: &Path, sandboxed: bool) -> PathBuf {
    match path.strip_prefix(HOST_ROOT) {
        Ok(below) if sandboxed && ["usr", "etc"].iter().any(|root| below.starts_with(root)) => {
            Path::new("/").join(below)
        }
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(command: &Command) -> Vec<String> {
        std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|word| word.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn outside_a_sandbox_a_program_is_started_as_it_is() {
        let command = command_for(OsStr::new("gio"), Some(Path::new("/home/u")), false);
        assert_eq!(words(&command), ["gio"]);
        assert_eq!(command.get_current_dir(), Some(Path::new("/home/u")));
        assert_eq!(
            seen_for(Path::new("/usr/share/mime"), false),
            Path::new("/usr/share/mime")
        );
        assert_eq!(
            named_for(Path::new("/run/host/usr/bin/x"), false),
            Path::new("/run/host/usr/bin/x")
        );
    }

    #[test]
    fn in_a_sandbox_it_is_started_on_the_desktop() {
        let command = command_for(
            OsStr::new("-odd"),
            Some(Path::new("/run/host/usr/bin")),
            true,
        );
        let expected = [
            "flatpak-spawn",
            "--host",
            "--directory=/usr/bin",
            "--",
            "-odd",
        ];
        assert_eq!(words(&command), expected);
        assert_eq!(command.get_current_dir(), None);
    }

    #[test]
    fn the_systems_folders_are_read_where_the_sandbox_shows_them() {
        let seen = |path| seen_for(Path::new(path), true);
        assert_eq!(
            seen("/usr/share/icons"),
            Path::new("/run/host/usr/share/icons")
        );
        assert_eq!(
            seen("/etc/os-release"),
            Path::new("/run/host/etc/os-release")
        );
        assert_eq!(
            seen("/home/u/.local/share"),
            Path::new("/home/u/.local/share")
        );
        // A folder whose name only starts the same is not the system's.
        assert_eq!(seen("/usrlocal/x"), Path::new("/usrlocal/x"));
        assert_eq!(
            seen("/var/lib/flatpak/exports/share/applications/a.desktop"),
            Path::new("/run/host/share/applications/a.desktop")
        );

        let named = |path| named_for(Path::new(path), true);
        assert_eq!(named("/run/host/usr/bin/ls"), Path::new("/usr/bin/ls"));
        assert_eq!(named("/run/host/etc"), Path::new("/etc"));
        assert_eq!(named("/run/host/share/x"), Path::new("/run/host/share/x"));
        assert_eq!(named("/home/u/a.txt"), Path::new("/home/u/a.txt"));
    }
}
