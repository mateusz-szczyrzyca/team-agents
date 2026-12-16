//! Authoritative base commits for daemon decisions, independent of writable git refs.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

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

/// The server's base commits read during one pass of `team_life`, by repository and base branch.
///
/// A pass is one `team_life` call. Inside it the owner asks the server once per base branch and reuses the answer, so
/// one look at many teams runs one `ls-remote` per repository instead of one per decision. Outside a pass the memo is
/// closed: a request, a run end or a tick reads the server every time, as it did before. A merge forgets the answer of
/// its repository (see [`PassBaseTips::forget`]). A base moved on GitHub by someone else during one pass is seen at the
/// next pass.
#[derive(Debug, Default)]
pub(super) struct PassBaseTips {
    /// The kept commits while a pass is open; `None` while closed, which is the default. Boxed so that the memo adds
    /// one pointer to the owner: the futures of its callers hold the owner, and the `large_futures` size limit is
    /// otherwise crossed. Locked only inside the methods, never across an `.await`.
    entries: Mutex<Option<Box<Tips>>>,
}

/// The commits kept by a pass, by repository and base branch.
type Tips = BTreeMap<(RepoName, BranchName), CommitId>;

impl PassBaseTips {
    /// Opens a pass with no commit kept yet.
    pub(super) fn open(&self) {
        *self.entries() = Some(Box::new(Tips::new()));
    }

    /// Closes the pass and drops what it kept, so that the next read asks the server.
    pub(super) fn close(&self) {
        *self.entries() = None;
    }

    /// The commit kept for `base` of `repo`; `None` while closed or when nothing is kept for the pair.
    pub(super) fn get(&self, repo: &RepoName, base: &BranchName) -> Option<CommitId> {
        self.entries().as_ref()?.get(&(repo.clone(), base.clone())).cloned()
    }

    /// Keeps `commit` as the server's answer for `base` of `repo`. Does nothing while closed, so an answer read outside
    /// a pass is never kept.
    pub(super) fn keep(&self, repo: &RepoName, base: &BranchName, commit: &CommitId) {
        if let Some(tips) = self.entries().as_mut() {
            tips.insert((repo.clone(), base.clone()), commit.clone());
        }
    }

    /// Drops every commit kept for `repo`: its base moved by a merge, so the next read in the pass asks the server.
    pub(super) fn forget(&self, repo: &RepoName) {
        if let Some(tips) = self.entries().as_mut() {
            tips.retain(|(held, _), _| held != repo);
        }
    }

    /// The entries, locked until the guard is dropped.
    fn entries(&self) -> MutexGuard<'_, Option<Box<Tips>>> {
        // A poisoned lock is taken as it is: the kept commits are only a cache of the server's answers, and at worst
        // one is read again.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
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
    /// A failed server lookup is returned: a local ref can never substitute for the server's answer. Within an open
    /// pass, the server's answer is reused, never replaced by a local ref.
    ///
    /// # Errors
    /// [`GitError`] if the remote cannot be read, its commit cannot be fetched, or the cache cannot be repaired.
    pub(super) async fn base_tip(&self, repo: &RepoName, git: &Git, base: &BranchName) -> Result<CommitId, GitError> {
        if let Some(kept) = self.base_tips.get(repo, base) {
            return Ok(kept);
        }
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
        self.base_tips.keep(repo, base, &remote);
        Ok(remote)
    }

    /// Forgets the base commits kept for `repo` within the open pass, because its base moved by a merge.
    pub(super) fn forget_base_tip(&self, repo: &RepoName) {
        self.base_tips.forget(repo);
    }
}

#[cfg(test)]
mod tests;
