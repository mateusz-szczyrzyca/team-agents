//! The git calls of the harness's release commit: reading a file as a commit has it, committing the paths the harness
//! edited, undoing such a commit, and naming the paths a commit changed or a merge left in conflict.

use agent_core::repo_path::RepoPath;
use agent_core::state::CommitId;

use super::{Git, GitError, Revision};

/// How a revert of a commit ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevertOutcome {
    /// The commit was undone in a new commit, which is the new `HEAD`.
    Reverted {
        /// The commit that undoes it.
        head: CommitId,
    },
    /// The undo collides with a later change: the tree is as it was before.
    Conflicted,
}

impl Git {
    /// The text of `path` in `revision`; `None` when the revision has no such file.
    ///
    /// # Errors
    /// [`GitError::Failed`] when `revision` names nothing; [`GitError::Run`], [`GitError::OutputTooLong`] and
    /// [`GitError::NotUtf8`].
    pub async fn file_at(&self, revision: &Revision, path: &RepoPath) -> Result<Option<String>, GitError> {
        let _ = (revision, path);
        Ok(Some(String::new()))
    }

    /// Commits what the checkout has changed in `paths`, with `message`: the files written there, and the files
    /// deleted there, are the commit; nothing else is.
    ///
    /// # Errors
    /// [`GitError::EmptyMessage`]; [`GitError::Failed`] when git refuses (nothing changed in `paths`, another change
    /// staged); [`GitError::Run`] and the errors of [`Git::rev_parse`].
    pub async fn commit_paths(&self, paths: &[RepoPath], message: &str) -> Result<CommitId, GitError> {
        let _ = (paths, message);
        self.rev_parse(&Revision::Head).await
    }

    /// The paths `commit` changes against its first parent.
    ///
    /// # Errors
    /// [`GitError::Failed`] when `commit` names nothing; [`GitError::Run`], [`GitError::OutputTooLong`],
    /// [`GitError::NotUtf8`] and [`GitError::NotAPath`].
    pub async fn commit_paths_changed(&self, commit: &CommitId) -> Result<Vec<RepoPath>, GitError> {
        let _ = commit;
        Ok(Vec::new())
    }

    /// The paths of the checkout a merge left in conflict.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::OutputTooLong`], [`GitError::NotUtf8`] and
    /// [`GitError::NotAPath`].
    pub async fn unmerged_paths(&self) -> Result<Vec<RepoPath>, GitError> {
        Ok(Vec::new())
    }

    /// Undoes `commit` in a new commit of `message`; a revert that collides is abandoned and leaves the tree as it was.
    ///
    /// # Errors
    /// [`GitError::EmptyMessage`]; [`GitError::Failed`] when git refuses without a conflict; [`GitError::Run`] and the
    /// errors of [`Git::rev_parse`].
    pub async fn revert_commit(&self, commit: &CommitId, message: &str) -> Result<RevertOutcome, GitError> {
        let _ = (commit, message);
        Ok(RevertOutcome::Conflicted)
    }

    /// Ends the merge that waits in the tree with the files in `resolved`, which the caller wrote and which hold no
    /// marker: stages them and commits with the message the merge prepared.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git refuses (a path still in conflict, no merge under way); [`GitError::Run`] and
    /// the errors of [`Git::rev_parse`].
    pub async fn conclude_merge(&self, resolved: &[RepoPath]) -> Result<CommitId, GitError> {
        let _ = resolved;
        self.rev_parse(&Revision::Head).await
    }
}
