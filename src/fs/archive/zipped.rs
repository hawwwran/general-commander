//! Reading a zip, and writing one anew.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{Datelike, TimeZone, Timelike};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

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
            members.leave_out();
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

/// The time as a zip keeps it, where it can: a zip knows no year before 1980.
fn stamp(time: SystemTime) -> Option<zip::DateTime> {
    let time = chrono::DateTime::<chrono::Local>::from(time);
    zip::DateTime::from_date_and_time(
        time.year().try_into().ok()?,
        time.month().try_into().ok()?,
        time.day().try_into().ok()?,
        time.hour().try_into().ok()?,
        time.minute().try_into().ok()?,
        time.second().try_into().ok()?,
    )
    .ok()
}

/// A member's path as a zip names it.
fn name(path: &Path, is_dir: bool) -> io::Result<String> {
    let name = path.to_str().ok_or_else(|| {
        let text = format!("{} is a name a zip cannot keep", path.display());
        io::Error::new(io::ErrorKind::InvalidInput, text)
    })?;
    Ok(format!("{name}{}", if is_dir { "/" } else { "" }))
}

/// Writes into `new` a zip of these members. What `original` has of them goes over
/// as it is there, compressed or not, in the order it has there: some zips are read
/// by programs that want a certain member first.
pub(super) fn write(original: File, new: File, members: &Members) -> io::Result<()> {
    let mut source = ZipArchive::new(BufReader::new(original))?;
    let mut writer = ZipWriter::new(BufWriter::new(new));
    writer.set_raw_comment(source.comment().into())?;
    let mut stored: Vec<(usize, &Path, bool)> = members
        .all()
        .filter_map(|(path, member)| match member.origin {
            Origin::Stored { ordinal, .. } => Some((ordinal, path, member.kind == Kind::Dir)),
            _ => None,
        })
        .collect();
    stored.sort();
    for (ordinal, path, is_dir) in stored {
        writer.raw_copy_file_rename(source.by_index_raw(ordinal)?, name(path, is_dir)?)?;
    }
    for (path, member) in members.all() {
        match &member.origin {
            Origin::Bare if member.kind == Kind::Dir => {
                writer.add_directory(name(path, false)?, SimpleFileOptions::default())?;
            }
            Origin::Waiting(spool) => {
                let mut options = SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Deflated)
                    .unix_permissions(member.mode.unwrap_or(0o644))
                    .large_file(member.size >= u64::from(u32::MAX));
                if let Some(stamp) = member.modified.and_then(stamp) {
                    options = options.last_modified_time(stamp);
                }
                writer.start_file(name(path, false)?, options)?;
                io::copy(&mut File::open(spool)?, &mut writer)?;
            }
            _ => {}
        }
    }
    let new = writer.finish()?.into_inner().map_err(io::Error::from)?;
    new.sync_all()
}
