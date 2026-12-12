//! Replacement of a run's token in the files a run leaves behind, once the run has ended.

use std::path::Path;

use agent_core::protocol::ControlToken;

#[cfg(test)]
mod tests;

/// Text that takes the place of a token in a file. Equal to the marker of the history's redaction, so a reader sees one
/// kind of redaction everywhere.
pub(crate) const MARKER: &str = "[REDACTED]";

/// Bytes read per step of the scrub (stub: the constant the tests use, not yet used by the code).
const CHUNK_BYTES: usize = 64 * 1024;

/// Why a file that may hold a run's token could not be cleaned.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ScrubError {
    /// The file could not be read, so it is not known whether it holds the token.
    #[error("cannot read {path:?} to remove a run's token")]
    Read {
        /// File that was being read.
        path: std::path::PathBuf,
        /// Filesystem failure.
        source: std::io::Error,
    },
    /// The cleaned copy could not be written or put in place of the file.
    #[error("cannot rewrite {path:?} without a run's token")]
    Write {
        /// File that was being rewritten.
        path: std::path::PathBuf,
        /// Filesystem failure.
        source: std::io::Error,
    },
    /// The path is not a regular file (stub: not yet returned).
    #[error("{path:?} is not a regular file")]
    NotRegular {
        /// Path that was refused.
        path: std::path::PathBuf,
    },
}

/// Replaces every occurrence of `token` in the file at `path` with the marker `[REDACTED]`. The file is rewritten, through a
/// temporary file renamed over it, only when the token occurs in it; any other file is left untouched.
///
/// Returns whether the file was rewritten. An empty token matches nothing and changes nothing.
///
/// # Errors
/// [`ScrubError::Read`] when the file cannot be read, [`ScrubError::Write`] when the cleaned copy cannot be written or
/// renamed over it.
pub fn scrub_file(path: &Path, token: &ControlToken) -> Result<bool, ScrubError> {
    let needle = token.expose().as_bytes();
    // An empty needle would match everywhere; no token is empty, so there is nothing to remove.
    if needle.is_empty() {
        return Ok(false);
    }
    let bytes = std::fs::read(path).map_err(|source| ScrubError::Read {
        path: path.to_owned(),
        source,
    })?;
    if find(&bytes, needle).is_none() {
        return Ok(false);
    }
    let cleaned = replace_all(&bytes, needle);
    write_replacing(path, &cleaned).map_err(|source| ScrubError::Write {
        path: path.to_owned(),
        source,
    })?;
    Ok(true)
}

/// The position of the first occurrence of `needle` in `haystack`; `needle` must not be empty.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// A copy of `bytes` in which every occurrence of `needle` is [`MARKER`]; `needle` must not be empty.
fn replace_all(bytes: &[u8], needle: &[u8]) -> Vec<u8> {
    let mut cleaned = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some(at) = find(rest, needle) {
        // `find` returns a position inside `rest`, and the occurrence ends inside it too.
        let (Some(before), Some(after)) = (rest.get(..at), rest.get(at + needle.len()..)) else {
            break;
        };
        cleaned.extend_from_slice(before);
        cleaned.extend_from_slice(MARKER.as_bytes());
        rest = after;
    }
    cleaned.extend_from_slice(rest);
    cleaned
}

/// Writes `bytes` to a temporary file beside `path`, syncs it, and renames it over `path`, so a reader sees either the
/// old file or the new one.
fn write_replacing(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().unwrap_or_default();
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(name);
    temporary_name.push(".scrub");
    let temporary = path.with_file_name(temporary_name);
    {
        let mut file = std::fs::File::create(&temporary)?;
        std::io::Write::write_all(&mut file, bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&temporary, path)
}
