//! Authoritative base commits for daemon decisions, independent of writable git refs.

use agent_core::config::RepoName;
use agent_core::history::RunStart;
use agent_core::ids::{BranchName, RunId, TaskId};
use agent_core::log::LogEvent;
use agent_core::state::{CommitId, Timestamp};
use agent_runtime::git::{Git, GitError, Revision};

use super::Owner;

/// The most recent pool run in a repository, independent of its live dispatch and team.
#[derive(Debug)]
pub(super) struct RepositoryRun {
    /// When the run started, compared with member run starts.
    at: Timestamp,
    /// Stable tie breaker for runs with the same start time.
    run: RunId,
    /// Task to attribute even after the pool request has settled.
    task: TaskId,
}

/// The server's base commits read during one pass of the owner's `team_life`, by repository and base branch.
///
/// Stub: nothing is kept yet.
#[derive(Debug, Default)]
pub(super) struct PassBaseTips;

impl PassBaseTips {
    /// Opens a pass. Stub: does nothing.
    pub(super) fn open(&self) {}

    /// Closes the pass. Stub: does nothing.
    pub(super) fn close(&self) {}

    /// The commit kept for the base. Stub: always a miss.
    pub(super) fn get(&self, _repo: &RepoName, _base: &BranchName) -> Option<CommitId> {
        None
    }

    /// Keeps the commit of the base. Stub: does nothing.
    pub(super) fn keep(&self, _repo: &RepoName, _base: &BranchName, _commit: &CommitId) {}

    /// Drops the commits kept for the repository. Stub: does nothing.
    pub(super) fn forget(&self, _repo: &RepoName) {}
}

impl Owner {
    /// Forgets the base commits kept for `repo` after its base moved. Stub: does nothing.
    pub(super) fn forget_base_tip(&self, _repo: &RepoName) {}
}

impl Owner {
    /// Retains pool attribution before the run can finish and its dispatch records disappear.
    pub(super) fn remember_pool_base_task(&mut self, run: &RunStart) {
        let Some(team) = self.parts.state.team(&run.team) else {
            return;
        };
        let latest = self.pool_dispatch.last_repo_runs.entry(team.repo().clone());
        let newer = RepositoryRun {
            at: run.at,
            run: run.run.clone(),
            task: run.task.clone(),
        };
        match latest {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(newer);
            }
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                if (newer.at, &newer.run) > (entry.get().at, &entry.get().run) {
                    entry.insert(newer);
                }
            }
        }
    }

    /// The latest member or pool run whose task is attached to a repaired base cache warning.
    fn last_base_task(&self, repo: &RepoName) -> Option<&str> {
        self.parts
            .state
            .teams()
            .iter()
            .filter(|team| team.repo() == repo)
            .flat_map(|team| {
                team.crew()
                    .roster()
                    .into_iter()
                    .map(|(_, member)| member)
                    .chain(team.reviewers().iter())
            })
            .filter_map(|member| {
                member
                    .runs()
                    .last()
                    .map(|run| (run.started_at(), run.id(), member.task()))
            })
            .chain(
                self.pool_dispatch
                    .last_repo_runs
                    .get(repo)
                    .map(|run| (run.at, &run.run, &run.task)),
            )
            .max_by_key(|(at, run, _)| (*at, *run))
            .map(|(_, _, task)| task.as_str())
    }

    /// Reads and fetches the server's base commit, repairing a moved tracking cache before returning the immutable tip.
    /// A failed server lookup is returned: a local ref can never substitute for the server's answer.
    ///
    /// # Errors
    /// [`GitError`] if the remote cannot be read, its commit cannot be fetched, or the cache cannot be repaired.
    pub(super) async fn base_tip(&self, repo: &RepoName, git: &Git, base: &BranchName) -> Result<CommitId, GitError> {
        let remote = git.ls_remote(base).await?;
        let found = match git.rev_parse(&Revision::RemoteBranch(base.clone())).await {
            Ok(found) => Some(found),
            // A repository with no cached base is initialised without claiming that a run moved it.
            Err(GitError::UnknownRevision { .. }) => None,
            Err(error) => return Err(error),
        };
        git.fetch_commit(&remote).await?;
        if found.as_ref() != Some(&remote) {
            // Asked before the repair, while the cached commit is still referenced: a cache that is only behind the
            // server (main advanced by a merge) moved nothing, so it is updated without blaming a run (#894).
            let moved = match &found {
                Some(found) => {
                    !git.is_ancestor(&Revision::Commit(found.clone()), &Revision::Commit(remote.clone()))
                        .await?
                }
                None => false,
            };
            git.set_ref(&format!("refs/remotes/origin/{base}"), &remote).await?;
            if let Some(found) = found.filter(|_| moved) {
                let task = self.last_base_task(repo);
                tracing::warn!(event = LogEvent::BaseRefMoved.as_str(), %repo, %base, %found, %remote, task,
                    "the local base cache differed from the remote and was set back");
            }
        }
        Ok(remote)
    }
}

#[cfg(test)]
mod tests;
