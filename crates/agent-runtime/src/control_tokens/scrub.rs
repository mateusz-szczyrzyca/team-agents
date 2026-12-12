//! Replacement of a run's token in the files a run leaves behind, once the run has ended.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use agent_core::protocol::ControlToken;

#[cfg(test)]
mod tests;

/// Text that takes the place of a token in a file. Equal to the marker of the history's redaction, so a reader sees one
/// kind of redaction everywhere.
pub(crate) const MARKER: &str = "[REDACTED]";

/// Bytes read from a file per step of the scrub. The memory a scrub holds is this, the bytes kept back for a token that
/// may straddle two steps, and the replaced text of one step: none of it grows with the size of the file.
const CHUNK_BYTES: usize = 64 * 1024;

/// Why a file that may hold a run's token could not be cleaned.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ScrubError {
    /// The file could not be read, so it is not known whether it holds the token.
    #[error("cannot read {path:?} to remove a run's token")]
    Read {
        /// File that was being read.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// The cleaned copy could not be written or put in place of the file.
    #[error("cannot rewrite {path:?} without a run's token")]
    Write {
        /// File that was being rewritten.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// The path is a symbolic link, a directory or another non-regular file: it is never read through or replaced, since
    /// a run that can write its own directory could otherwise point the cleanup at a file of the user's.
    #[error("{path:?} is not a regular file, so a run's token is not removed from it")]
    NotRegular {
        /// Path that was refused.
        path: PathBuf,
    },
}

/// Replaces every occurrence of `token` in the file at `path` with the marker `[REDACTED]`. The file is rewritten, through a
/// temporary file renamed over it, only when the token occurs in it; any other file is left untouched.
///
/// The file is read in steps of `CHUNK_BYTES`, twice when it holds the token (first to find out, then to rewrite), so the
/// memory used does not grow with the file. The cleaned copy is created under a random name in the same directory with
/// mode `0600`, and it is removed when the rewrite fails. A symbolic link at `path` is replaced, not followed.
///
/// Returns whether the file was rewritten. An empty token matches nothing and changes nothing.
///
/// # Errors
/// [`ScrubError::NotRegular`] when `path` is not a regular file, [`ScrubError::Read`] when the file cannot be read,
/// [`ScrubError::Write`] when the cleaned copy cannot be written or renamed over it.
pub fn scrub_file(path: &Path, token: &ControlToken) -> Result<bool, ScrubError> {
    let needle = token.expose().as_bytes();
    // An empty needle would match everywhere; no token is empty, so there is nothing to remove.
    if needle.is_empty() {
        return Ok(false);
    }
    ensure_regular(path)?;
    let mut file = open_regular(path)?;
    let found = replace_stream(&file, io::sink(), needle).map_err(|err| err.at(path))?;
    if found == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(0)).map_err(|source| ScrubError::Read {
        path: path.to_owned(),
        source,
    })?;
    rewrite(path, &file, needle)?;
    Ok(true)
}

/// Refuses every path that is not a regular file. `symlink_metadata` looks at the link itself, not at its target.
fn ensure_regular(path: &Path) -> Result<(), ScrubError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|source| ScrubError::Read {
        path: path.to_owned(),
        source,
    })?;
    if metadata.file_type().is_file() {
        return Ok(());
    }
    Err(ScrubError::NotRegular { path: path.to_owned() })
}

/// Opens `path` for reading without following a link, and checks the open descriptor is a regular file. Both passes of
/// the scrub read this one descriptor, so a file swapped for a link after the check is never read.
fn open_regular(path: &Path) -> Result<File, ScrubError> {
    let descriptor = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|errno| ScrubError::Read {
        path: path.to_owned(),
        source: errno.into(),
    })?;
    let file = File::from(descriptor);
    let metadata = file.metadata().map_err(|source| ScrubError::Read {
        path: path.to_owned(),
        source,
    })?;
    if !metadata.file_type().is_file() {
        return Err(ScrubError::NotRegular { path: path.to_owned() });
    }
    Ok(file)
}

/// Writes the cleaned copy of `path`, read from `input`, to a random temporary file beside it and renames that over
/// `path`, so a reader sees either the old file or the new one. The temporary file is removed when any step fails.
fn rewrite(path: &Path, input: &File, needle: &[u8]) -> Result<(), ScrubError> {
    let write_error = |source: io::Error| ScrubError::Write {
        path: path.to_owned(),
        source,
    };
    let Some(parent) = path.parent() else {
        return Err(write_error(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the file has no directory to hold the cleaned copy",
        )));
    };
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(write_error)?;
    replace_stream(input, temporary.as_file_mut(), needle).map_err(|err| err.at(path))?;
    temporary.as_file().sync_all().map_err(write_error)?;
    temporary.persist(path).map_err(|persist| write_error(persist.error))?;
    Ok(())
}

/// Why a step of the scrub failed: the input or the output side, with the filesystem failure.
#[derive(Debug)]
enum StreamError {
    /// Reading the input failed.
    Read(io::Error),
    /// Writing the output failed.
    Write(io::Error),
}

impl StreamError {
    /// The scrub error for a failure while handling `path`.
    fn at(self, path: &Path) -> ScrubError {
        match self {
            Self::Read(source) => ScrubError::Read {
                path: path.to_owned(),
                source,
            },
            Self::Write(source) => ScrubError::Write {
                path: path.to_owned(),
                source,
            },
        }
    }
}

/// Copies `reader` to `writer` with every occurrence of `needle` replaced by [`MARKER`], and returns how many were
/// replaced. A step reads at most `CHUNK_BYTES`; the last `needle.len() - 1` bytes are kept back, since they may be
/// the start of an occurrence that the next step completes. `needle` must not be empty.
fn replace_stream<R: Read, W: Write>(mut reader: R, mut writer: W, needle: &[u8]) -> Result<usize, StreamError> {
    let keep = needle.len().saturating_sub(1);
    let mut chunk = vec![0_u8; CHUNK_BYTES];
    let mut pending: Vec<u8> = Vec::with_capacity(CHUNK_BYTES + needle.len());
    let mut replaced = 0;
    loop {
        let read = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(StreamError::Read(err)),
        };
        pending.extend(chunk.iter().take(read));
        replaced += write_matches(&mut pending, needle, keep, false, &mut writer)?;
    }
    replaced += write_matches(&mut pending, needle, keep, true, &mut writer)?;
    Ok(replaced)
}

/// Writes the part of `pending` that is settled and removes it from `pending`: every occurrence in it is replaced, and the
/// last `keep` bytes stay, unless `last` is set, when everything is settled. Returns the number of replacements.
fn write_matches<W: Write>(
    pending: &mut Vec<u8>,
    needle: &[u8],
    keep: usize,
    last: bool,
    writer: &mut W,
) -> Result<usize, StreamError> {
    let mut emitted = Vec::with_capacity(pending.len());
    let mut from = 0;
    let mut replaced = 0;
    while let Some(start) = find_from(pending, from, needle) {
        emitted.extend_from_slice(part(pending, from..start)?);
        emitted.extend_from_slice(MARKER.as_bytes());
        from = start + needle.len();
        replaced += 1;
    }
    let settled = if last {
        pending.len()
    } else {
        pending.len().saturating_sub(keep).max(from)
    };
    emitted.extend_from_slice(part(pending, from..settled)?);
    writer.write_all(&emitted).map_err(StreamError::Write)?;
    pending.drain(..settled);
    Ok(replaced)
}

/// The position of the first occurrence of `needle` in `bytes` at or after `from`.
fn find_from(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let tail = bytes.get(from..)?;
    tail.windows(needle.len())
        .position(|window| window == needle)
        .map(|at| at + from)
}

/// The bytes at `range` of `bytes`. A range that does not fit is a bug in the scrub, reported as an input error rather than
/// a panic.
fn part(bytes: &[u8], range: Range<usize>) -> Result<&[u8], StreamError> {
    bytes.get(range).ok_or_else(|| {
        StreamError::Read(io::Error::new(
            io::ErrorKind::InvalidData,
            "the scrub stepped outside the bytes it read",
        ))
    })
}
