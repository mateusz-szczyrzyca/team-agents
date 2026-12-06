//! Collects release-policy inputs without changing the legacy git path.

use agent_core::config::{PublicationMode, Release};
use agent_core::decide::checks::{FileChange, release::ReleaseText};
use agent_core::repo_path::{PathPatterns, RepoPath};
use agent_core::state::CommitId;
use agent_runtime::git::{Git, GitError};

/// The release table applies only to per-item teams.
#[cfg_attr(not(test), expect(dead_code, reason = "wired after the release input tests pass"))]
pub(super) fn policy(_release: Option<&Release>, _publication: PublicationMode) -> Option<&Release> {
    None
}

/// Reads the changed release files and all versioned crate directories at either end of the diff.
#[cfg_attr(not(test), expect(dead_code, reason = "wired after the release input tests pass"))]
pub(super) async fn inputs(
    _git: &Git,
    _base: &CommitId,
    _head: &CommitId,
    _settings: &Release,
    _files: &[FileChange],
    _versioned: &PathPatterns,
) -> Result<(Vec<RepoPath>, Vec<ReleaseText>), GitError> {
    Ok((Vec::new(), Vec::new()))
}

#[cfg(test)]
mod tests;
