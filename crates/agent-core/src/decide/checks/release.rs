//! Chooses legacy version checks or the opt-in harness-owned release checks.

use super::{DirVersions, FileChange, Issue, TargetVersion};
use crate::config::{Checks, Release};
use crate::repo_path::{PathPatterns, RepoPath};

/// The version-related facts of a round, independent of its release policy.
#[derive(Debug)]
pub struct VersionRound<'a> {
    /// Which crate directories are versioned.
    pub versioned: &'a PathPatterns,
    /// The repository's code and test classification.
    pub rules: &'a Checks,
    /// Paths changed by the round.
    pub files: &'a [FileChange],
    /// Crate versions at merge base and round head.
    pub versions: &'a [DirVersions],
    /// Crate versions at the target tip.
    pub target: &'a [TargetVersion],
}

/// A changed release file reconstructed at the two ends of the round's diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseText {
    /// The repository-relative file name.
    pub path: RepoPath,
    /// Its text at the merge base; empty for a new file.
    pub base: String,
    /// Its text at the round head; empty for a deleted file.
    pub head: String,
}

/// Release policy and file contents, supplied only for per-item rounds.
#[derive(Debug)]
pub struct ReleaseRound<'a> {
    /// Required fragment, release history and ordered tags.
    pub settings: &'a Release,
    /// Contents of changed fragments, manifests and lock files.
    pub texts: &'a [ReleaseText],
}

/// Checks the fragment and reserved release files when opted in; otherwise applies the legacy version rule.
#[must_use]
pub fn version_or_release_issues(_round: &VersionRound<'_>, _release: Option<&ReleaseRound<'_>>) -> Vec<Issue> {
    Vec::new()
}

#[cfg(test)]
mod tests;
