//! The version rule of the checks before a review: a round that changes the code of a versioned directory raises that
//! directory's version by one minor, and a round that raises it changes something.
//!
//! Which directories are versioned comes from the repository's `versioned_dirs` list; a directory is a versioned crate
//! when its `Cargo.toml` has a `version = "X.Y.Z"` line in its `[package]` table. The daemon reads the versions with git;
//! the rule here decides from them.

use std::fmt;

use super::{FileChange, Issue};
use crate::config::Checks;
use crate::repo_path::{PathPatterns, RepoPath};

/// The file of a versioned directory that holds its version.
pub const MANIFEST: &str = "Cargo.toml";

/// A version `major.minor.patch` of a versioned directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CrateVersion {
    /// The first number: a round never changes it.
    pub major: u64,
    /// The second number: a round that changes code raises it by one.
    pub minor: u64,
    /// The third number: a round that raises the minor sets it to 0.
    pub patch: u64,
}

impl fmt::Display for CrateVersion {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl CrateVersion {
    /// The version a round that changes the code must give the directory: minor + 1, patch 0.
    #[must_use]
    pub fn raised(&self) -> Self {
        *self
    }
}

/// The version of the `[package]` that `manifest`, the text of a `Cargo.toml`, declares in a line `version = "X.Y.Z"`;
/// none when it has no such line (a workspace member that inherits its version, or no `[package]`).
#[must_use]
pub fn package_version(manifest: &str) -> Option<CrateVersion> {
    let _ = manifest;
    None
}

/// The versions of one directory before and after a round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirVersions {
    /// The directory.
    pub dir: RepoPath,
    /// Its version at the merge base; none when it was not a versioned crate there.
    pub base: Option<CrateVersion>,
    /// Its version at the head; none when it is not a versioned crate there.
    pub head: Option<CrateVersion>,
}

/// The directories of `versioned` that contain a file `files` changes (where a file moved from too): the ones whose
/// versions are to be read.
#[must_use]
pub fn version_candidates(versioned: &PathPatterns, files: &[FileChange]) -> Vec<RepoPath> {
    let _ = (versioned, files);
    Vec::new()
}

/// The issues of the version rule in a round that changes `files` and whose directories have `versions`: for each
/// directory of `versioned` with a version at the merge base and at the head, `VersionNotRaised` when the round changes a file of it that is neither a test (by the `test_paths` of
/// `rules`) nor its `Cargo.toml` and the version is not the base's raised, and `VersionRaisedWithoutChange` when the
/// version differs and the round changes nothing else there but tests. An empty `versioned` finds nothing.
#[must_use]
pub fn version_issues(
    versioned: &PathPatterns,
    rules: &Checks,
    files: &[FileChange],
    versions: &[DirVersions],
) -> Vec<Issue> {
    let _ = (versioned, rules, files, versions);
    Vec::new()
}

#[cfg(test)]
mod tests {}
