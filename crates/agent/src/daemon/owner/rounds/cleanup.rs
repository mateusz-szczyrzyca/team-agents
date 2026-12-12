//! Best-effort worktree cleanup after all the team's rounds have merged.

use std::path::PathBuf;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, RepoName};
use agent_core::ids::{AgentName, RoundId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::state::{Completion, ItemPhase, Team};
use agent_core::status::TaskStatus;
use agent_runtime::git::{RemoveMode, TreeState};
use agent_runtime::process::error_chain;

use super::{Owner, PublishError, agent_name};

/// The outcome of checking and releasing one merged task's worktree.
#[derive(Debug)]
enum Cleanup {
    /// Git removed the checkout and retained its branch.
    Removed,
    /// Uncommitted work must remain available for inspection.
    Dirty,
    /// At least one commit has not reached a known branch on origin.
    Unpushed,
}

/// Whether `task` still works for an open round of `team` other than `closed`: the round has a run of the task, or the
/// task leads the team, which leads every round. The build directory of such a task is kept when `closed` ends.
pub(in crate::daemon::owner) fn held_by_open_round(team: &Team, task: &TaskId, closed: &RoundId) -> bool {
    let leads = team
        .crew()
        .roster()
        .into_iter()
        .any(|(role, member)| role == Role::Coordinator && member.task() == task);
    team.open_rounds().filter(|round| round.id() != closed).any(|round| {
        leads
            || team
                .members_in(round.id())
                .iter()
                .any(|(_, member)| member.task() == task)
    })
}

impl Owner {
    /// Removes the `target/` directories of all tasks of `round`, including those of kept worktrees. A task whose run is
    /// still going keeps its directory until the run ends, so a build in progress is not cut short.
    pub(in crate::daemon::owner) fn cleanup_round_targets(&mut self, team_id: &TeamId, round: &RoundId) {
        let Some(team) = self.parts.state.team(team_id) else {
            return;
        };
        let mut tasks: Vec<TaskId> = team
            .members_in(round)
            .into_iter()
            .map(|(_, member)| member.task().clone())
            .collect();
        // The lead is in no run's rounds when it only led: with the last round gone nothing needs its build directory.
        if let Some((_, lead)) = team
            .crew()
            .roster()
            .into_iter()
            .find(|(role, _)| *role == Role::Coordinator)
            && !tasks.contains(lead.task())
        {
            tasks.push(lead.task().clone());
        }
        let (kept, removable): (Vec<_>, Vec<_>) = tasks
            .into_iter()
            .partition(|task| held_by_open_round(team, task, round));
        let targets: Vec<(TaskId, PathBuf)> = removable
            .into_iter()
            .map(|task| {
                let dir = self.parts.store.home().worktree_dir(team.repo(), &task);
                (task, dir)
            })
            .collect();
        for task in kept {
            agent_runtime::history::log_decision(
                "build_directory",
                &format!("task={task}, round={round}"),
                "kept: another open round holds the task",
            );
        }
        for (task, worktree_dir) in targets {
            if self.in_flight.contains(&task) || self.parked.contains_key(&task) {
                self.deferred_rounds.insert(task.clone(), round.clone());
                self.deferred_targets.insert(task, worktree_dir);
            } else {
                self.remove_target(&task, &worktree_dir);
            }
        }
    }

    /// Releases completed workspaces only after every item is done, at least one merged, and no round is open.
    /// Cleanup is a side effect: failure is logged and never reverses a durable merge or prevents team closure.
    pub(in crate::daemon::owner) async fn cleanup_merged_worktrees(&mut self, team_id: &TeamId) {
        // The checkpoints of the round are taken from its worktrees, before they are removed, and so are its snapshots
        // pruned: git needs a worktree of the repository to run in.
        self.flush_checkpoints().await;
        self.remember_checkouts().await;
        self.prune_merged_rounds().await;
        let Some(team) = self.parts.state.team(team_id) else {
            return;
        };
        if team.open_rounds().next().is_some() {
            return;
        }
        // The team ended by a merge: every item is done, and at least one by its pull request; the others the list
        // ticked before the team started.
        let mut merged = false;
        for item in team.items() {
            let ItemPhase::Done { completion } = item.phase() else {
                return;
            };
            match completion {
                Completion::Merged { .. } => merged = true,
                Completion::Listed => {}
            }
        }
        if !merged {
            return;
        }
        let members = team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(team.reviewers());
        let mut kept = Vec::new();
        for member in members {
            if member.status() == TaskStatus::Running {
                continue;
            }
            let result = match agent_name(member.agent()) {
                Ok(agent) => self.cleanup_worktree(team.repo(), member.task(), &agent).await,
                Err(error) => {
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team_id,
                        task = %member.task(), error = %error_chain(&error),
                        "the merged worktree is kept: its agent identity cannot be read");
                    continue;
                }
            };
            match result {
                Ok(Cleanup::Removed) => {}
                Ok(Cleanup::Dirty) => {
                    kept.push(self.worktree_target(team.repo(), member.task()));
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(),
                        team = %team_id, task = %member.task(),
                        "the merged worktree is kept: uncommitted changes");
                }
                Ok(Cleanup::Unpushed) => {
                    kept.push(self.worktree_target(team.repo(), member.task()));
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(),
                        team = %team_id, task = %member.task(),
                        "the merged worktree is kept: commits not on origin");
                }
                Err(error) => {
                    kept.push(self.worktree_target(team.repo(), member.task()));
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(),
                        team = %team_id, task = %member.task(), error = %error_chain(&error),
                        "the merged worktree cannot be removed and is kept");
                }
            }
        }
        for (task, worktree_dir) in kept {
            self.remove_target(&task, &worktree_dir);
        }
    }

    /// The task and the directory of its worktree, whose build directory is removed for a worktree kept at the end of
    /// its team: the round closed before its work was finished, so its directory may hold a build made since.
    fn worktree_target(&self, repo: &RepoName, task: &TaskId) -> (TaskId, PathBuf) {
        (task.clone(), self.parts.store.home().worktree_dir(repo, task))
    }

    /// Removes one clean, pushed worktree using Git's normal safety checks; its branches are never deleted.
    async fn cleanup_worktree(
        &self,
        repo: &RepoName,
        task: &TaskId,
        agent: &AgentName,
    ) -> Result<Cleanup, PublishError> {
        let git = self.worktree_git(repo, task, agent)?;
        if let TreeState::Dirty(_) = git.tree_state().await? {
            return Ok(Cleanup::Dirty);
        }
        git.refresh_origin_branches().await?;
        if !git.head_on_origin().await? {
            return Ok(Cleanup::Unpushed);
        }
        let path = self.parts.store.home().worktree_dir(repo, task);
        let text = path.to_str().ok_or_else(|| PublishError::Path {
            path: path.clone(),
            source: None,
        })?;
        let absolute = AbsolutePath::from_str(text).map_err(|source| PublishError::Path {
            path,
            source: Some(source),
        })?;
        let common = git.common_dir().await?;
        let checkout = match common.parent() {
            Some(parent) if common.file_name() == Some(std::ffi::OsStr::new(".git")) => parent.to_path_buf(),
            _ => common,
        };
        let checkout_text = checkout.to_str().ok_or_else(|| PublishError::Path {
            path: checkout.clone(),
            source: None,
        })?;
        let checkout_abs = AbsolutePath::from_str(checkout_text).map_err(|source| PublishError::Path {
            path: checkout,
            source: Some(source),
        })?;
        // Remove the worktree from the repository's own checkout, not from a handle bound to the directory being
        // deleted: post-command metadata validation on the deleted worktree would otherwise report ENOENT as a
        // boundary refusal and fail the already-merged task.
        self.git_at(&checkout_abs, agent)
            .worktree_remove(&absolute, RemoveMode::Clean)
            .await?;
        Ok(Cleanup::Removed)
    }
}

#[cfg(test)]
mod tests;
