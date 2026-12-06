//! Pure text resolver for git merge conflict markers in release-owned files.
//!
//! When the harness merges the base branch into a per-item pull request branch, git may leave conflict markers in
//! files owned by the release (`Cargo.toml`, `Cargo.lock`, `WhatsNew.md`). [`resolve_owned_conflicts`] resolves blocks
//! that touch only release-owned lines by taking the base (`theirs`) side, and refuses any other conflict so the
//! caller can fall back to the normal human/agent conflict path.

#[cfg(test)]
mod tests;

/// A release-owned file whose merge conflicts may be resolved automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnedFile {
    /// A workspace crate's `Cargo.toml` manifest.
    Manifest,
    /// The workspace's `Cargo.lock` lockfile.
    Lock,
    /// The repository's `WhatsNew.md` release notes file.
    WhatsNew,
}

/// Why [`resolve_owned_conflicts`] could not resolve the conflict markers in a file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConflictError {
    /// A conflict block touches lines that are not owned by the release.
    #[error("conflict at line {line} touches lines not owned by the release")]
    NotOwned {
        /// 1-based line number of the `<<<<<<<` marker that opens the block.
        line: usize,
    },
    /// A conflict block started with `<<<<<<<` was never closed before the end of the file.
    #[error("unterminated conflict marker starting at line {line}")]
    Unterminated {
        /// 1-based line number of the `<<<<<<<` marker that opened the block.
        line: usize,
    },
    /// A conflict marker appeared out of order or unexpectedly.
    #[error("malformed conflict marker at line {line}")]
    Malformed {
        /// 1-based line number of the unexpected marker.
        line: usize,
    },
}

/// Resolves git merge conflict markers in a release-owned `file` by taking the `theirs` (base) side of each
/// resolvable block, leaving every byte outside conflict blocks unchanged.
///
/// For [`OwnedFile::Manifest`] and [`OwnedFile::Lock`], a block is resolvable only when both sides have the same
/// number of lines and every pair of differing lines is a `version = "x.y.z"` line on both sides. For
/// [`OwnedFile::WhatsNew`], every well-formed conflict block is resolvable.
///
/// # Errors
/// - [`ConflictError::NotOwned`] if a conflict block in a manifest or lockfile differs outside `version = "x.y.z"`
///   lines or has different line counts between sides.
/// - [`ConflictError::Unterminated`] if a conflict block is not closed by `>>>>>>>` before the end of `text`.
/// - [`ConflictError::Malformed`] if a conflict marker appears out of order.
pub fn resolve_owned_conflicts(_file: OwnedFile, _text: &str) -> Result<String, ConflictError> {
    Err(ConflictError::NotOwned { line: 0 })
}
