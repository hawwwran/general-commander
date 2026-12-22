//! Reading a tar, with what it is compressed with taken off on the way, and writing
//! one anew, compressed as it was.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ruzstd::decoding::{FrameDecoder, StreamingDecoder};

use super::{Kind, Member, Members, Origin, Packing, clean};
use crate::fs::{Progress, pump};
use crate::scratch;

/// Whether these first bytes of a file are the header of a tar's first member: the
/// header ends in a sum over itself, which other files do not have by chance.
pub(super) fn begins(start: &[u8]) -> bool {
    let Some(header) = start.get(..512) else {
        return false;
    };
    let told = &header[148..156];
    let told = told
        .iter()
        .filter(|digit| (b'0'..=b'7').contains(digit))
        .fold(0u32, |sum, digit| sum * 8 + u32::from(digit - b'0'));
    // The sum is made with its own field read as spaces.
    let sum: u32 = header
        .iter()
        .enumerate()
        .map(|(place, byte)| match place {
            148..156 => u32::from(b' '),
            _ => u32::from(*byte),
        })
        .sum();
    header[..100].iter().any(|byte| *byte != 0) && told == sum
}

/// The frames of a zstd file one after another: the decoder reads one, and a
/// compressor with many threads writes many.
struct Frames<R: BufRead> {
    frame: Option<StreamingDecoder<R, FrameDecoder>>,
    rest: Option<R>,
}

impl<R: BufRead> Read for Frames<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.frame.is_none() {
                let Some(mut rest) = self.rest.take() else {
                    return Ok(0);
                };
                if rest.fill_buf()?.is_empty() {
                    return Ok(0);
                }
                let frame =
                    StreamingDecoder::new(rest).map_err(|err| io::Error::other(err.to_string()))?;
                self.frame = Some(frame);
            }
            let Some(frame) = &mut self.frame else {
                return Ok(0);
            };
            let count = frame.read(buffer)?;
            if count > 0 || buffer.is_empty() {
                return Ok(count);
            }
            self.rest = self.frame.take().map(StreamingDecoder::into_inner);
        }
    }
}

impl Packing {
    fn reader(self, file: File) -> Box<dyn Read> {
        match self {
            Self::None => Box::new(BufReader::new(file)),
            Self::Gzip => Box::new(flate2::read::MultiGzDecoder::new(file)),
            Self::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
            Self::Xz => Box::new(lzma_rust2::XzReader::new(BufReader::new(file), true)),
            Self::Zstd => Box::new(Frames {
                frame: None,
                rest: Some(BufReader::new(file)),
            }),
        }
    }
}

pub(super) fn index(file: &Path, packing: Packing) -> io::Result<Members> {
    let mut archive = tar::Archive::new(packing.reader(File::open(file)?));
    let mut members = Members::default();
    for (ordinal, entry) in archive.entries()?.enumerate() {
        let entry = entry?;
        let header = entry.header();
        let kind = header.entry_type();
        // Notes for the whole tar, as the one `git archive` writes: no member.
        if kind.is_pax_global_extensions() {
            continue;
        }
        let path = entry.path()?;
        // `./`, the root itself, as a tar of a folder's content begins: no member.
        let names_root = |part| matches!(part, Component::CurDir | Component::RootDir);
        if path.components().all(names_root) {
            continue;
        }
        let Some(path) = clean(&path) else {
            members.leave_out();
            continue;
        };
        let mut member = Member {
            kind: Kind::File,
            size: entry.size(),
            modified: (header.mtime().ok())
                .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds)),
            mode: header.mode().ok().map(|mode| mode & 0o7777),
            origin: Origin::Stored {
                ordinal,
                at: Some(entry.raw_file_position()),
            },
        };
        if kind.is_dir() {
            member.kind = Kind::Dir;
            member.size = 0;
        } else if kind.is_symlink() {
            let Some(target) = entry.link_name()? else {
                members.leave_out();
                continue;
            };
            member.kind = Kind::Link(Some(target.into_owned()));
            member.size = 0;
        } else if kind.is_hard_link() {
            // Another name of a member that came before: its content is that one's.
            let named = entry.link_name()?.as_deref().and_then(clean);
            let Some(Member {
                kind: Kind::File,
                size,
                origin: Origin::Stored { at, .. },
                ..
            }) = named.and_then(|named| members.get(&named))
            else {
                members.leave_out();
                continue;
            };
            member.size = *size;
            member.origin = Origin::Stored { ordinal, at: *at };
        } else if kind.is_gnu_sparse() {
            // Its content is not in one piece: only reading the tar gives it.
            member.origin = Origin::Stored { ordinal, at: None };
        } else if !kind.is_file() && !kind.is_contiguous() {
            members.leave_out();
            continue;
        }
        members.put(path, member);
    }
    Ok(members)
}

/// The content of the member at that place in the order, found by reading the tar
/// from its start.
pub(super) fn read(
    file: File,
    packing: Packing,
    ordinal: usize,
    sink: &mut dyn Write,
    progress: Progress,
) -> io::Result<()> {
    let mut archive = tar::Archive::new(packing.reader(file));
    let mut entry = (archive.entries()?.nth(ordinal))
        .ok_or_else(|| io::Error::other("The archive changed while it was read"))??;
    pump(&mut entry, sink, progress)
}

/// The tar without its compression, as a file in the scratch directory.
pub(super) fn unpack(file: File, packing: Packing) -> io::Result<PathBuf> {
    let unpacked = scratch::file("unpacked.tar".as_ref())?;
    let copied = File::create(&unpacked)
        .and_then(|mut plain| io::copy(&mut packing.reader(file), &mut plain));
    match copied {
        Ok(_) => Ok(unpacked),
        Err(err) => {
            scratch::discard(&unpacked);
            Err(err)
        }
    }
}

/// What a tar being written goes through.
enum Packer<W: Write> {
    Plain(W),
    Gzip(flate2::write::GzEncoder<W>),
    Bzip2(bzip2::write::BzEncoder<W>),
    Xz(lzma_rust2::XzWriter<W>),
}

impl<W: Write> Packer<W> {
    fn new(packing: Packing, sink: W) -> io::Result<Self> {
        Ok(match packing {
            Packing::None => Self::Plain(sink),
            Packing::Gzip => Self::Gzip(flate2::write::GzEncoder::new(
                sink,
                flate2::Compression::default(),
            )),
            Packing::Bzip2 => Self::Bzip2(bzip2::write::BzEncoder::new(
                sink,
                bzip2::Compression::default(),
            )),
            Packing::Xz => {
                let options = lzma_rust2::XzOptions::with_preset(6);
                Self::Xz(lzma_rust2::XzWriter::new(sink, options)?)
            }
            // The encoder there is knows one level, the weakest, and stops the
            // program when the disk is full.
            Packing::Zstd => return Err(io::Error::other("zstd is only read")),
        })
    }

    fn finish(self) -> io::Result<W> {
        match self {
            Self::Plain(sink) => Ok(sink),
            Self::Gzip(encoder) => encoder.finish(),
            Self::Bzip2(encoder) => encoder.finish(),
            Self::Xz(encoder) => encoder.finish(),
        }
    }
}

impl<W: Write> Write for Packer<W> {
    fn write(&mut self, piece: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(sink) => sink.write(piece),
            Self::Gzip(encoder) => encoder.write(piece),
            Self::Bzip2(encoder) => encoder.write(piece),
            Self::Xz(encoder) => encoder.write(piece),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(sink) => sink.flush(),
            Self::Gzip(encoder) => encoder.flush(),
            Self::Bzip2(encoder) => encoder.flush(),
            Self::Xz(encoder) => encoder.flush(),
        }
    }
}

fn seconds(time: Option<SystemTime>) -> u64 {
    let since = time
        .unwrap_or_else(SystemTime::now)
        .duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// Writes into `new` a tar of these members, compressed as `original` is. What
/// `original` has of them goes over with its header, under the path it has now.
pub(super) fn write(
    original: File,
    packing: Packing,
    new: File,
    members: &Members,
) -> io::Result<()> {
    let wanted: HashMap<usize, &Path> = members
        .all()
        .filter_map(|(path, member)| match member.origin {
            Origin::Stored { ordinal, .. } => Some((ordinal, path)),
            _ => None,
        })
        .collect();
    let mut source = tar::Archive::new(packing.reader(original));
    let mut builder = tar::Builder::new(Packer::new(packing, BufWriter::new(new))?);
    for (ordinal, entry) in source.entries()?.enumerate() {
        let mut entry = entry?;
        let Some(path) = wanted.get(&ordinal) else {
            continue;
        };
        let mut header = entry.header().clone();
        // The size may stand in a header before this one, which is not copied.
        header.set_size(entry.size());
        let kind = header.entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            let target = entry.link_name()?.map(|target| target.into_owned());
            builder.append_link(&mut header, path, target.unwrap_or_default())?;
        } else if kind.is_dir() {
            builder.append_data(&mut header, path.join(""), io::empty())?;
        } else {
            builder.append_data(&mut header, path, &mut entry)?;
        }
    }
    for (path, member) in members.all() {
        let mut header = tar::Header::new_gnu();
        header.set_mtime(seconds(member.modified));
        match &member.origin {
            Origin::Bare if member.kind == Kind::Dir => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(0o755);
                header.set_size(0);
                builder.append_data(&mut header, path.join(""), io::empty())?;
            }
            Origin::Waiting(spool) => {
                header.set_mode(member.mode.unwrap_or(0o644));
                header.set_size(member.size);
                builder.append_data(&mut header, path, File::open(spool)?)?;
            }
            _ => {}
        }
    }
    let new = builder.into_inner()?.finish()?;
    new.into_inner().map_err(io::Error::from)?.sync_all()
}
