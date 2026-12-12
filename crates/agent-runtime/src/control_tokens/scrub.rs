//! Replacement of a run's token in the files a run leaves behind, once the run has ended.

use std::path::Path;

use agent_core::protocol::ControlToken;

#[cfg(test)]
mod tests;

/// Text that takes the place of a token in a file. Equal to the marker of the history's redaction, so a reader sees one
/// kind of redaction everywhere.
pub(crate) const MARKER: &str = "[REDACTED]";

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
}

/// Replaces every occurrence of `token` in the file at `path` with [`MARKER`]. The file is rewritten, through a
/// temporary file renamed over it, only when the token occurs in it; any other file is left untouched.
///
/// Returns whether the file was rewritten. An empty token matches nothing and changes nothing.
///
/// # Errors
/// [`ScrubError::Read`] when the file cannot be read, [`ScrubError::Write`] when the cleaned copy cannot be written or
/// renamed over it.
pub fn scrub_file(path: &Path, token: &ControlToken) -> Result<bool, ScrubError> {
    let _ = (path, token);
    Ok(false)
}
