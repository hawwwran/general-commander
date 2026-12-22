//! Reading a zip.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::TimeZone;
use zip::ZipArchive;

use super::{Kind, Member, Members, Origin, clean};
use crate::fs::{Progress, pump};

/// A link's content is what it points to: a path, which is never longer than this.
const LONGEST_LINK: u64 = 4096;

/// A zip keeps the time as the clock on the wall showed it, with no zone: it is read
/// as a time of this machine's zone.
fn time(stamp: zip::DateTime) -> Option<SystemTime> {
    chrono::Local
        .with_ymd_and_hms(
            stamp.year().into(),
            stamp.month().into(),
            stamp.day().into(),
            stamp.hour().into(),
            stamp.minute().into(),
            stamp.second().into(),
        )
        .earliest()
        .map(SystemTime::from)
}

pub(super) fn index(file: &Path) -> io::Result<Members> {
    let archive = ZipArchive::new(BufReader::new(File::open(file)?))?;
    let mut members = Members::default();
    for ordinal in 0..archive.len() {
        let entry = archive.by_index_data(ordinal)?;
        let Some(path) = entry.enclosed_name().as_deref().and_then(clean) else {
            continue;
        };
        let kind = if entry.is_dir() {
            Kind::Dir
        } else if entry.is_symlink() {
            Kind::Link(None)
        } else {
            Kind::File
        };
        let member = Member {
            size: if kind == Kind::File { entry.size() } else { 0 },
            kind,
            modified: entry.last_modified().and_then(time),
            mode: entry.unix_mode().map(|mode| mode & 0o7777),
            origin: Origin::Stored { ordinal, at: None },
        };
        members.put(path, member);
    }
    Ok(members)
}

pub(super) fn read(
    file: File,
    ordinal: usize,
    sink: &mut dyn Write,
    progress: Progress,
) -> io::Result<()> {
    let mut archive = ZipArchive::new(BufReader::new(file))?;
    let mut member = archive.by_index(ordinal)?;
    pump(&mut member, sink, progress)
}

pub(super) fn link_target(file: File, ordinal: usize) -> io::Result<PathBuf> {
    let mut archive = ZipArchive::new(BufReader::new(file))?;
    let mut target = Vec::new();
    (archive.by_index(ordinal)?)
        .take(LONGEST_LINK)
        .read_to_end(&mut target)?;
    Ok(OsString::from_vec(target).into())
}
