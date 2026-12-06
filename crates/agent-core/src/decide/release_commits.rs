//! The commits the harness makes for a release in a per-item pull request: the release commit, which raises the versions
//! and writes the WhatsNew entry, and the revert that undoes it when the base moved on. Their subjects are fixed forms, so
//! that the daemon recognises them again on the branch; this module writes and reads those forms and tells which release
//! commit of a branch is still in force.

use crate::decide::checks::CrateVersion;
use crate::state::{CommitId, PrNumber};

/// A crate whose version a release commit raised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedCrate {
    /// The crate's tag: the last component of its directory.
    pub tag: String,
    /// The version the release commit gave it.
    pub version: CrateVersion,
}

/// What a commit subject says the commit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseCommit {
    /// The release commit of the pull request `pr`.
    Release {
        /// The pull request the release is for.
        pr: PrNumber,
    },
    /// The commit that undoes the release commit of the pull request `pr`.
    Revert {
        /// The pull request whose release it undoes.
        pr: PrNumber,
    },
}

/// The subject of the release commit of `pr` that raised `crates`: `Release agent 0.225.0, agent-core 0.224.0 for #582`.
#[must_use]
pub fn release_subject(crates: &[ReleasedCrate], pr: PrNumber) -> String {
    let _ = (crates, pr);
    String::new()
}

/// The subject of the commit that undoes the release commit of `pr`: `Revert the release for #582`.
#[must_use]
pub fn revert_subject(pr: PrNumber) -> String {
    let _ = pr;
    String::new()
}

/// What `subject` says its commit is, when it has exactly the form [`release_subject`] or [`revert_subject`] writes.
#[must_use]
pub fn release_commit_kind(subject: &str) -> Option<ReleaseCommit> {
    let _ = subject;
    None
}

/// The release commit of the list that is still in force: `commits`, oldest first, with what each is; a revert undoes the
/// release commit before it. `None` when the branch has no release commit or the last one was reverted.
#[must_use]
pub fn pending_release(commits: &[(CommitId, ReleaseCommit)]) -> Option<&CommitId> {
    let _ = commits;
    None
}

#[cfg(test)]
mod tests;
