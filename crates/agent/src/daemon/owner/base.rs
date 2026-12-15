//! Authoritative base commits for daemon decisions, independent of writable git refs.

use agent_core::config::RepoName;
use agent_core::ids::BranchName;
use agent_core::log::LogEvent;
use agent_core::state::CommitId;
use agent_runtime::git::{Git, GitError, Revision};

use super::Owner;

impl Owner {
    /// The latest member run whose task is attached to a repaired base cache warning.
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
            git.set_ref(&format!("refs/remotes/origin/{base}"), &remote).await?;
            if let Some(found) = found {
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
