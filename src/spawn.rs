//! Starting other programs: the desktop's tools the app leans on, and what the user
//! opens from it.

use std::io;
use std::process::{Command, Stdio};
use std::thread;

/// Starts a program that outlives the call, with nothing to read and nowhere to write.
pub fn detached(mut command: Command) -> io::Result<()> {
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

/// Runs a tool to its end; when it fails, the error is what it said.
pub fn checked(mut command: Command) -> io::Result<Vec<u8>> {
    let output = command.stdin(Stdio::null()).output()?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let said = String::from_utf8_lossy(&output.stderr);
        Err(io::Error::other(said.trim().to_owned()))
    }
}
