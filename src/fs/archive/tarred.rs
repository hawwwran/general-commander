//! Reading a tar, with what it is compressed with taken off on the way.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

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
        let Some(path) = clean(&entry.path()?) else {
            continue;
        };
        let header = entry.header();
        let kind = header.entry_type();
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
                continue;
            };
            member.size = *size;
            member.origin = Origin::Stored { ordinal, at: *at };
        } else if kind.is_gnu_sparse() {
            // Its content is not in one piece: only reading the tar gives it.
            member.origin = Origin::Stored { ordinal, at: None };
        } else if !kind.is_file() && !kind.is_contiguous() {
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
