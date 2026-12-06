//! The commits the harness makes for a release in a per-item pull request: the release commit, which raises the versions
//! and writes the `WhatsNew` entry, and the revert that undoes it when the base moved on. Their subjects are fixed forms, so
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
    let raised: Vec<String> = crates
        .iter()
        .map(|released| format!("{} {}", released.tag, released.version))
        .collect();
    format!("{RELEASE_PREFIX}{}{PR_MARK}{pr}", raised.join(", "))
}

/// The subject of the commit that undoes the release commit of `pr`: `Revert the release for #582`.
#[must_use]
pub fn revert_subject(pr: PrNumber) -> String {
    format!("{REVERT_PREFIX}{PR_MARK}{pr}")
}

/// What `subject` says its commit is, when it has exactly the form [`release_subject`] or [`revert_subject`] writes.
#[must_use]
pub fn release_commit_kind(subject: &str) -> Option<ReleaseCommit> {
    if let Some(rest) = subject.strip_prefix(REVERT_PREFIX) {
        return pull_request(rest.strip_prefix(PR_MARK)?).map(|pr| ReleaseCommit::Revert { pr });
    }
    let rest = subject.strip_prefix(RELEASE_PREFIX)?;
    let (crates, number) = rest.rsplit_once(PR_MARK)?;
    if !crates.split(", ").all(is_released_crate) {
        return None;
    }
    pull_request(number).map(|pr| ReleaseCommit::Release { pr })
}

/// The release commit of the list that is still in force: `commits`, oldest first, with what each is; a revert undoes the
/// release commit before it. `None` when the branch has no release commit or the last one was reverted.
#[must_use]
pub fn pending_release(commits: &[(CommitId, ReleaseCommit)]) -> Option<&CommitId> {
    let (last, kind) = commits.last()?;
    match kind {
        ReleaseCommit::Release { .. } => Some(last),
        ReleaseCommit::Revert { .. } => None,
    }
}

/// How the subject of a release commit starts.
const RELEASE_PREFIX: &str = "Release ";

/// How the subject of a revert of a release commit starts.
const REVERT_PREFIX: &str = "Revert the release";

/// What comes between the rest of a subject and the number of the pull request.
const PR_MARK: &str = " for #";

/// The pull request that `digits` number: ASCII digits only, and not zero.
fn pull_request(digits: &str) -> Option<PrNumber> {
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().map(PrNumber::new)
}

/// Whether `entry` is `<tag> <major>.<minor>.<patch>`.
fn is_released_crate(entry: &str) -> bool {
    let Some((tag, version)) = entry.split_once(' ') else {
        return false;
    };
    let numbers: Vec<&str> = version.split('.').collect();
    !tag.is_empty()
        && !tag.contains(' ')
        && numbers.len() == 3
        && numbers
            .iter()
            .all(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests;
