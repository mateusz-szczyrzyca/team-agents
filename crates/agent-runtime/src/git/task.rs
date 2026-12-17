//! Deferred bound-Git factory and sticky task-scoped refusal registry for the daemon.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use agent_core::config::{AbsolutePath, Secret};
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use tokio::sync::Notify;

use crate::git::trusted::{BoundaryError, BoundaryIssue};
use crate::git::{CommitIdentity, Git};
use crate::process::error_chain;
use crate::store::Home;

#[cfg(test)]
mod tests;

/// Why a daemon Git command in a task or verification checkout was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TaskGitIssue {
    /// A boundary metadata or creation-record invariant failed.
    Refused(BoundaryIssue),
    /// Inspecting the protected record or worktree metadata failed.
    Inspect,
}

impl TaskGitIssue {
    /// Classifies a [`BoundaryError`] without inspecting formatted text.
    #[must_use]
    pub const fn from_error(error: &BoundaryError) -> Self {
        match error {
            BoundaryError::Refused { issue, .. } => Self::Refused(*issue),
            BoundaryError::Inspect { .. } => Self::Inspect,
        }
    }

    /// Stable label recorded in `git_boundary_refused` log events.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Refused(issue) => issue.label(),
            Self::Inspect => "inspect",
        }
    }
}

/// One sticky boundary refusal attributed to its owning task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskGitRefusal {
    /// Task whose worktree or verification checkout failed the boundary check.
    pub task: TaskId,
    /// Worktree or verification checkout path that failed validation.
    pub worktree: AbsolutePath,
    /// Structured refusal cause.
    pub issue: TaskGitIssue,
    /// Diagnostic chain from the originating [`BoundaryError`].
    pub detail: String,
}

impl TaskGitRefusal {
    /// Human-readable task failure message naming the worktree and refusal cause.
    #[must_use]
    pub fn failure_reason(&self) -> String {
        format!(
            "git boundary refused for {}: its .git or its git admin directory was changed ({})",
            self.worktree.as_path().display(),
            self.detail
        )
    }
}

/// One recorded refusal and whether the owner loop has already acknowledged it.
#[derive(Debug)]
struct RecordedRefusal {
    /// The first boundary refusal observed for the task.
    refusal: TaskGitRefusal,
    /// Set once the owner has drained this refusal; `check()` remains sticky.
    acknowledged: bool,
}

/// Shared registry state behind [`TaskGit`] clones.
#[derive(Debug, Default)]
struct TaskGitState {
    /// Immutable daemon credential shared by every clone and both handle kinds.
    github_token: Option<Secret>,
    /// First observed refusal per owning task.
    refusals: Mutex<BTreeMap<TaskId, RecordedRefusal>>,
    /// Wakes the owner loop whenever a new refusal is recorded.
    notify: Notify,
}

/// Deferred recorded-worktree binding carried by a [`Git`] handle created through [`TaskGit::git`].
#[derive(Debug, Clone)]
pub(super) struct DeferredTaskGit {
    /// Owning task credited with any refusal from this handle.
    pub(super) task: TaskId,
    /// Worktree or verification checkout path whose identity record is loaded before execution.
    pub(super) worktree: AbsolutePath,
    /// Shared daemon factory and refusal registry.
    pub(super) factory: TaskGit,
}

impl DeferredTaskGit {
    /// Records the refusal on the shared registry and emits `git_boundary_refused`.
    pub(super) fn record(&self, error: &BoundaryError) {
        self.factory.record_refusal(&self.task, &self.worktree, error);
    }
}

/// Shared daemon factory for bound task Git handles and their sticky refusal reports.
#[derive(Debug, Clone)]
pub struct TaskGit {
    /// Daemon home holding protected creation records.
    home: Home,
    /// Sticky refusal reports shared across all clones.
    inner: Arc<TaskGitState>,
}

impl TaskGit {
    /// Creates a new factory and empty refusal registry for `home`.
    #[must_use]
    pub fn new(home: Home) -> Self {
        Self {
            home,
            inner: Arc::new(TaskGitState::default()),
        }
    }

    /// Creates a daemon factory using its configured GitHub credential.
    #[must_use]
    pub fn from_settings(home: Home, settings: &crate::settings::Settings) -> Self {
        Self {
            home,
            inner: Arc::new(TaskGitState {
                github_token: settings.secrets.github_token().cloned(),
                ..TaskGitState::default()
            }),
        }
    }

    /// Returns Git for a repository outside the protected task worktrees.
    #[must_use]
    pub fn checkout(&self, dir: AbsolutePath, commit: CommitIdentity) -> Git {
        Git::new(dir, commit).with_github_token(self.inner.github_token.clone())
    }

    /// Daemon home backing this factory's protected identity store.
    #[must_use]
    pub const fn home(&self) -> &Home {
        &self.home
    }

    /// Returns a Git handle for `worktree` whose recorded identity is loaded and validated before every command,
    /// attributing any refusal to `task`.
    #[must_use]
    pub fn git(&self, task: &TaskId, worktree: &AbsolutePath, commit: CommitIdentity) -> Git {
        Git::for_deferred_task(
            DeferredTaskGit {
                task: task.clone(),
                worktree: worktree.clone(),
                factory: self.clone(),
            },
            commit,
        )
        .with_github_token(self.inner.github_token.clone())
    }

    /// Returns `Err` if `task` has recorded any boundary refusal (even after acknowledgment).
    ///
    /// # Errors
    /// Returns the first [`TaskGitRefusal`] observed for `task`.
    pub fn check(&self, task: &TaskId) -> Result<(), TaskGitRefusal> {
        // The map holds only independent per-task entries; recovering after poison keeps every recorded refusal.
        let guard = self.inner.refusals.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.get(task) {
            Some(recorded) => Err(recorded.refusal.clone()),
            None => Ok(()),
        }
    }

    /// Returns all unacknowledged refusals in deterministic task order.
    #[must_use]
    pub fn pending(&self) -> Vec<TaskGitRefusal> {
        // Simple read of independent per-task entries; poison recovery preserves refusals.
        let guard = self.inner.refusals.lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .values()
            .filter(|entry| !entry.acknowledged)
            .map(|entry| entry.refusal.clone())
            .collect()
    }

    /// Marks `task`'s refusal as drained from `pending()` while keeping `check()` sticky.
    pub fn acknowledge(&self, task: &TaskId) {
        // Single-flag update on an existing entry; poison recovery preserves consistency.
        let mut guard = self.inner.refusals.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.get_mut(task) {
            entry.acknowledged = true;
        }
    }

    /// Waits until a refusal is recorded.
    pub async fn notified(&self) {
        self.inner.notify.notified().await;
    }

    /// Records the first boundary refusal for `task`, emits `git_boundary_refused`, and wakes the owner.
    pub(crate) fn record_refusal(&self, task: &TaskId, worktree: &AbsolutePath, error: &BoundaryError) {
        let issue = TaskGitIssue::from_error(error);
        let detail = error_chain(error);
        tracing::warn!(
            event = LogEvent::GitBoundaryRefused.as_str(),
            task = %task,
            worktree = %worktree.as_path().display(),
            issue = issue.label(),
            detail = %detail,
            "task git boundary refused: its .git or its git admin directory was changed"
        );
        let refusal = TaskGitRefusal {
            task: task.clone(),
            worktree: worktree.clone(),
            issue,
            detail,
        };
        let inserted = {
            // Retain the first observed refusal so later repair or secondary errors cannot overwrite the root cause.
            let mut guard = self.inner.refusals.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.entry(task.clone()) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(RecordedRefusal {
                        refusal,
                        acknowledged: false,
                    });
                    true
                }
                std::collections::btree_map::Entry::Occupied(_) => false,
            }
        };
        if inserted {
            self.inner.notify.notify_one();
        }
    }
}
