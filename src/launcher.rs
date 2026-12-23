//! Enter on a file: a program is run, anything else opens in the application the
//! desktop has for it.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::host;
use crate::spawn;

/// Blocks until the desktop has taken the file; a program it starts is not waited for.
pub fn open(path: &Path) -> io::Result<()> {
    if is_program(path) {
        run(path)
    } else {
        open_with_default(path)
    }
}

/// The executable bit alone does not tell: every file of a FAT or NTFS mount has it. A
/// program also starts as one, with the ELF magic or a `#!` line.
pub fn is_program(path: &Path) -> bool {
    let executable = fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0);
    if !executable {
        return false;
    }
    let mut start = [0u8; 4];
    let read = File::open(path).and_then(|mut file| file.read(&mut start));
    read.is_ok_and(|count| {
        start[..count].starts_with(b"\x7fELF") || start[..count].starts_with(b"#!")
    })
}

fn run(path: &Path) -> io::Result<()> {
    let path = host::named(path);
    let command = match path.parent() {
        Some(dir) => host::command_in(&path, dir),
        None => host::command(&path),
    };
    spawn::detached(command)
}

/// Opens the file in the application the desktop has for it, also a program.
pub fn open_outside(path: &Path) -> io::Result<()> {
    open_with_default(path)
}

/// The address Files knows the file by. All but letters, digits and a few marks
/// is written as `%20`: a comma would split the list the address is sent in.
fn address(path: &Path) -> String {
    let mut address = String::from("file://");
    for byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                address.push(char::from(*byte));
            }
            _ => address.push_str(&format!("%{byte:02X}")),
        }
    }
    address
}

/// Has the desktop's file manager show the folder the file is in, with the file
/// marked: from there its own menu is one click away. Unless `marked`, the path is a
/// folder, which is shown itself.
pub fn show_in_files(path: &Path, marked: bool) -> io::Result<()> {
    let method = if marked { "ShowItems" } else { "ShowFolders" };
    let mut command = host::command("dbus-send");
    command.args([
        "--session",
        "--print-reply",
        "--dest=org.freedesktop.FileManager1",
        "--type=method_call",
        "/org/freedesktop/FileManager1",
    ]);
    command.arg(format!("org.freedesktop.FileManager1.{method}"));
    command.arg(format!("array:string:{}", address(&host::named(path))));
    command.arg("string:");
    spawn::checked(command).map(drop)
}

fn open_with_default(path: &Path) -> io::Result<()> {
    let mut command = host::command("gio");
    command.arg("open").arg(host::named(path));
    spawn::checked(command).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn an_address_keeps_nothing_that_could_split_it() {
        let address = address(Path::new("/home/u/a, b & c.txt"));
        assert_eq!(address, "file:///home/u/a%2C%20b%20%26%20c.txt");
    }

    fn file(dir: &TestDir, name: &str, content: &[u8], mode: u32) -> std::path::PathBuf {
        let path = dir.path().join(name);
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn a_program_is_executable_and_starts_as_one() {
        let dir = TestDir::new();
        assert!(is_program(&file(&dir, "script", b"#!/bin/sh\n", 0o755)));
        assert!(is_program(&file(&dir, "binary", b"\x7fELF\x02\x01", 0o755)));
        assert!(!is_program(&file(
            &dir,
            "photo.jpg",
            b"\xff\xd8\xff\xe0",
            0o755
        )));
        assert!(!is_program(&file(&dir, "plain.sh", b"#!/bin/sh\n", 0o644)));
        assert!(!is_program(&file(&dir, "empty", b"", 0o755)));
        assert!(!is_program(dir.path()));
    }
}
