//! A reviewer's worktree before its next run: put back at the head the review was asked for when it was moved elsewhere.

use agent_core::config::RepoName;
use agent_core::ids::{AgentName, BranchName, TaskId};
use agent_core::log::LogEvent;
use agent_core::state::{CommitId, ItemPhase, ReviewOutcome, Team};
use agent_runtime::git::{Revision, TreeState};
use agent_runtime::process::error_chain;

use super::{Owner, OwnerError};

/// What came of comparing the reviewer's worktree with the head its review was asked for.
enum RestoreOutcome {
    /// There is no kept reviewed tip, or the worktree already has it out.
    Unchanged,
    /// The worktree has changes, so it is left as it is and the run starts there.
    Dirty,
    /// The clean worktree was detached at the reviewed tip; it had `from` out.
    Detached {
        /// The commit the worktree had out.
        from: CommitId,
        /// The reviewed tip the review was asked for.
        to: CommitId,
    },
    /// Git could not read or move the worktree; the run starts as it is.
    Unreadable {
        /// The operation that failed.
        operation: &'static str,
        /// What git said.
        error: String,
    },
}

/// The branch of the pull request whose review `task` has pending, if any.
fn pending_review_branch(team: &Team, task: &TaskId) -> Option<BranchName> {
    team.items().iter().find_map(|progress| match progress.phase() {
        ItemPhase::InReview { pr, reviews }
            if reviews
                .iter()
                .any(|review| review.task == *task && matches!(review.outcome, ReviewOutcome::Pending)) =>
        {
            Some(pr.branch.clone())
        }
        ItemPhase::Pending
        | ItemPhase::InProgress { .. }
        | ItemPhase::InReview { .. }
        | ItemPhase::Fixing { .. }
        | ItemPhase::Approved { .. }
        | ItemPhase::Done { .. } => None,
    })
}

impl Owner {
    /// Puts the worktree of `task` on the branch its run works on and, for a reviewer, back at the head its pending review
    /// was asked for.
    ///
    /// # Errors
    /// [`OwnerError::LostTask`] when `task` is not in the state.
    pub(super) async fn prepare_worktree_for_run(&mut self, task: &TaskId) -> Result<(), OwnerError> {
        self.checkout_item_branch(task).await?;
        self.restore_reviewer_head(task).await
    }

    /// Before a run of `task`, puts a reviewer's clean worktree back at the head its pending review was asked for when the
    /// worktree was left at another commit. A worktree with uncommitted changes, or one git cannot read or move, is left
    /// as it is and the run starts; the review prompt still names the asked head.
    ///
    /// # Errors
    /// [`OwnerError::LostTask`] when `task` is not in the state.
    pub(super) async fn restore_reviewer_head(&self, task: &TaskId) -> Result<(), OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let Some(branch) = pending_review_branch(found.team, task) else {
            return Ok(());
        };
        let team = found.team.id().clone();
        let agent = found.member.agent().agent_name();
        let outcome = self
            .restore_reviewer_head_in(found.team.repo(), task, &agent, &branch)
            .await;
        let span = tracing::error_span!("task", team = %team, task = %task);
        let _entered = span.enter();
        match outcome {
            RestoreOutcome::Unchanged | RestoreOutcome::Dirty => {}
            RestoreOutcome::Detached { from, to } => tracing::info!(
                event = LogEvent::WorktreeSwitched.as_str(),
                from = %from,
                to = %to,
                "the reviewer's worktree was put back at the head its review was asked for"
            ),
            RestoreOutcome::Unreadable { operation, error } => tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                operation,
                error = %error,
                "the reviewer's worktree cannot be put back at the head its review was asked for: the run starts as it is"
            ),
        }
        Ok(())
    }

    /// Compares the worktree of `task` with the reviewed tip of `branch` and detaches it there when it is clean.
    async fn restore_reviewer_head_in(
        &self,
        repo: &RepoName,
        task: &TaskId,
        agent: &AgentName,
        branch: &BranchName,
    ) -> RestoreOutcome {
        let git = match self.worktree_git(repo, task, agent) {
            Ok(git) => git,
            Err(error) => {
                return RestoreOutcome::Unreadable {
                    operation: "open worktree",
                    error: error_chain(&error),
                };
            }
        };
        let tip = match git.reviewed_tip(branch).await {
            Ok(Some(tip)) => tip,
            Ok(None) => return RestoreOutcome::Unchanged,
            Err(error) => {
                return RestoreOutcome::Unreadable {
                    operation: "reviewed_tip",
                    error: error_chain(&error),
                };
            }
        };
        let head = match git.rev_parse(&Revision::Head).await {
            Ok(head) => head,
            Err(error) => {
                return RestoreOutcome::Unreadable {
                    operation: "rev_parse",
                    error: error_chain(&error),
                };
            }
        };
        if head == tip {
            return RestoreOutcome::Unchanged;
        }
        match git.tree_state().await {
            Ok(TreeState::Clean) => {}
            Ok(TreeState::Dirty(_)) => return RestoreOutcome::Dirty,
            Err(error) => {
                return RestoreOutcome::Unreadable {
                    operation: "tree_state",
                    error: error_chain(&error),
                };
            }
        }
        match git.detach(&tip).await {
            Ok(()) => RestoreOutcome::Detached { from: head, to: tip },
            Err(error) => RestoreOutcome::Unreadable {
                operation: "detach",
                error: error_chain(&error),
            },
        }
    }
}
