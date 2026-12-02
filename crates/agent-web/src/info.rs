//! The page `/info`: the versions of the build, the repositories on disk with their path, their `.git` size and local
//! branches, and their remote branches and open pull requests from GitHub, which are kept for a minute. Read-only:
//! nothing here writes into `AGENTS_HOME` or into a repository.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use agent_core::ids::BranchName;
use agent_core::state::{InvalidTimestamp, Timestamp};
use agent_runtime::github::RemotePullRequest;

/// How long a remote answer, a reply or a failure, is kept before GitHub is asked again.
pub(crate) const REMOTE_TTL: Duration = Duration::from_mins(1);

/// One local branch of a repository, as `git for-each-ref` lists it with the last commit on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalBranch {
    /// The name of the branch, without `refs/heads/`.
    pub(crate) name: String,
    /// The time of the last commit on the branch, the order of the page.
    pub(crate) committed: Timestamp,
    /// The short ID of the last commit on the branch.
    pub(crate) commit: String,
    /// The subject line of the last commit on the branch.
    pub(crate) subject: String,
}

/// Why the output of `git for-each-ref` cannot be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BranchListError {
    /// A line does not have the four tab-separated fields: name, commit time, short commit ID and subject.
    #[error("a branch line does not have four fields: {line:?}")]
    Fields {
        /// The line as git wrote it.
        line: String,
    },
    /// The commit time is not a whole number of seconds.
    #[error("a branch line has a commit time that is not a number: {line:?}")]
    Number {
        /// The line as git wrote it.
        line: String,
        /// Why the time was refused.
        source: std::num::ParseIntError,
    },
    /// The commit time is a number of seconds that the calendar cannot hold.
    #[error("a branch line has a commit time out of range: {line:?}")]
    Moment {
        /// The line as git wrote it.
        line: String,
        /// Why the time was refused.
        source: time::error::ComponentRange,
    },
    /// The moment is outside the years a timestamp of the harness holds.
    #[error("a branch line has a commit time the harness cannot hold: {line:?}")]
    Stamp {
        /// The line as git wrote it.
        line: String,
        /// Why the time was refused.
        source: InvalidTimestamp,
    },
}

/// Reads the output of `git for-each-ref` with the fields name, commit time in seconds, short commit ID and subject,
/// separated by tabs, one branch per line. The subject keeps any tab it holds.
///
/// # Errors
/// [`BranchListError`] for a line that is not four fields or whose time is not a moment the harness holds.
pub(crate) fn parse_branches(_text: &str) -> Result<Vec<LocalBranch>, BranchListError> {
    Ok(Vec::new())
}

/// Orders the branches for the page: the newest last commit first; branches with the same time by name.
pub(crate) fn order_branches(_branches: &mut [LocalBranch]) {}

/// What GitHub said about a repository: its remote branches and open pull requests, or why it could not say.
#[derive(Debug, Clone)]
pub(crate) enum Remote {
    /// GitHub answered.
    Known {
        /// The branches of the repository on GitHub.
        branches: Vec<BranchName>,
        /// The open pull requests of the repository.
        pulls: Vec<RemotePullRequest>,
    },
    /// GitHub could not be asked or did not answer; the page shows this line instead of the lists.
    Unavailable {
        /// What went wrong, for the human.
        reason: String,
    },
}

/// A remote answer and the moment it was read.
#[derive(Debug, Clone)]
struct Cached {
    /// When the answer was read.
    at: Instant,
    /// The answer.
    remote: Remote,
}

/// The remote answers of the repositories, by `owner/name`, each kept for [`REMOTE_TTL`]. Shared by the requests of the
/// page: the lock is held only for a lookup or an insert, never while GitHub is asked.
#[derive(Debug, Default)]
pub(crate) struct RemoteCache {
    /// The answers, by repository.
    entries: Mutex<BTreeMap<String, Cached>>,
}

impl RemoteCache {
    /// The answer kept for `repository` when it was read less than [`REMOTE_TTL`] before `now`.
    pub(crate) fn fresh(&self, _repository: &str, _now: Instant) -> Option<Remote> {
        None
    }

    /// Keeps `remote` as the answer for `repository`, read at `now`.
    pub(crate) fn store(&self, _repository: String, _now: Instant, _remote: Remote) {}
}

#[cfg(test)]
mod tests;
