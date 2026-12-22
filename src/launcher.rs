//! Enter on a file: a program is run, anything else opens in the application the
//! desktop has for it.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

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
fn is_program(path: &Path) -> bool {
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
    let mut command = Command::new(path);
    if let Some(dir) = path.parent() {
        command.current_dir(dir);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Waited for on a thread of its own, so that it leaves no zombie when it ends.
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn open_with_default(path: &Path) -> io::Result<()> {
    let output = Command::new("gio")
        .arg("open")
        .arg(path)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        let said = String::from_utf8_lossy(&output.stderr);
        Err(io::Error::other(said.trim().to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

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
