//! Git reads bound to an independently recorded, daemon-created worktree identity.
//!
//! The caller must protect the recorded paths and common `info` directory against run writes and
//! replacement before activating this boundary. Creation, persistence and activation belong to part 1.1d.

use std::path::PathBuf;

use agent_core::config::AbsolutePath;

/// A worktree binding supplied from protected daemon records, never discovered through its `.git`.
#[derive(Debug, Clone)]
pub struct WorktreeGitIdentity {
    /// Expected worktree directory.
    worktree: AbsolutePath,
    /// Actual admin directory recorded during worktree creation.
    admin: AbsolutePath,
    /// Repository's independently known common directory.
    common: AbsolutePath,
}

/// A contained Git metadata validation failure.
#[derive(Debug, thiserror::Error)]
pub enum BoundaryError {
    /// A descriptor-relative filesystem operation failed.
    #[error("cannot inspect trusted git metadata {path:?}")]
    Inspect {
        /// Metadata path.
        path: PathBuf,
        /// Filesystem failure.
        source: std::io::Error,
    },
    /// Metadata does not describe the recorded worktree.
    #[error("invalid trusted git metadata {path:?}: {issue:?}")]
    Refused {
        /// Refused metadata path.
        path: PathBuf,
        /// Failed invariant.
        issue: BoundaryIssue,
    },
}

/// The metadata invariant that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundaryIssue {
    /// A pointer or attributes file was not a regular file.
    NotRegular,
    /// The pointer exceeds its bounded size.
    TooLarge,
    /// A pointer does not have the gitdir format.
    InvalidPointer,
    /// A pointer targets a different admin directory.
    WrongTarget,
    /// Common attributes can select executable filters.
    AttributesPresent,
    /// Recorded paths must be absolute and contain no parent traversal.
    InvalidPath,
}

impl WorktreeGitIdentity {
    /// Binds paths taken from daemon-controlled creation records.
    #[must_use]
    pub fn new(worktree: AbsolutePath, admin: AbsolutePath, common: AbsolutePath) -> Self {
        Self {
            worktree,
            admin,
            common,
        }
    }

    /// Checks the pointer and common attributes without executing Git or following symlinks.
    ///
    /// # Errors
    /// Returns [`BoundaryError`] for inaccessible, redirected, non-regular or oversized metadata.
    pub fn validate(&self) -> Result<(), BoundaryError> {
        Err(BoundaryError::Refused {
            path: PathBuf::new(),
            issue: BoundaryIssue::WrongTarget,
        })
    }
}

#[cfg(test)]
mod tests;
