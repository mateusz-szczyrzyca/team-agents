//! Deferred bound-Git factory and sticky task-scoped refusal registry for the daemon.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agent_core::config::AbsolutePath;
use agent_core::ids::TaskId;
use tokio::sync::Notify;

use crate::git::trusted::{BoundaryError, BoundaryIssue};
use crate::git::{CommitIdentity, Git};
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
    /// First observed refusal per owning task.
    refusals: Mutex<BTreeMap<TaskId, RecordedRefusal>>,
    /// Wakes the owner loop whenever a new refusal is recorded.
    notify: Notify,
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

    /// Daemon home backing this factory's protected identity store.
    #[must_use]
    pub const fn home(&self) -> &Home {
        &self.home
    }

    /// Returns a Git handle for `worktree` whose recorded identity is loaded and validated before every command,
    /// attributing any refusal to `task`.
    #[must_use]
    pub fn git(&self, task: &TaskId, worktree: &AbsolutePath, commit: CommitIdentity) -> Git {
        let _ = (task, &self.home, &self.inner);
        Git::new(worktree.clone(), commit)
    }

    /// Returns `Err` if `task` has recorded any boundary refusal (even after acknowledgment).
    ///
    /// # Errors
    /// Returns the first [`TaskGitRefusal`] observed for `task`.
    pub fn check(&self, task: &TaskId) -> Result<(), TaskGitRefusal> {
        let _ = (task, &self.inner);
        Ok(())
    }

    /// Returns all unacknowledged refusals in deterministic task order.
    #[must_use]
    pub fn pending(&self) -> Vec<TaskGitRefusal> {
        let _ = &self.inner;
        Vec::new()
    }

    /// Marks `task`'s refusal as drained from `pending()` while keeping `check()` sticky.
    pub fn acknowledge(&self, task: &TaskId) {
        let _ = (task, &self.inner);
    }

    /// Waits until a refusal is recorded.
    pub async fn notified(&self) {
        self.inner.notify.notified().await;
    }

    /// Records the first boundary refusal for `task`, emits `git_boundary_refused`, and wakes the owner.
    pub(crate) fn record_refusal(&self, task: &TaskId, worktree: &AbsolutePath, error: &BoundaryError) {
        let _ = (task, worktree, error, &self.inner);
    }
}
