//! The git calls of the harness's release commit: reading a file as a commit has it, committing the paths the harness
//! edited, undoing such a commit, and naming the paths a commit changed or a merge left in conflict.

use agent_core::decide::foreign_commits::BranchCommit;
use agent_core::repo_path::RepoPath;
use agent_core::state::CommitId;

use super::{ExitReport, Git, GitError, GitOperation, Reach, Revision, arg, failed, whole};

/// A commit of a branch with the first line of its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitSubject {
    /// The commit.
    pub commit: CommitId,
    /// The number of the commit's parents: a release commit has one.
    pub parents: usize,
    /// The first line of its message.
    pub subject: String,
}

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
    /// Reads `path` from Git's reconstructed merge of the two parents, including conflict markers when they conflict.
    /// A commit with another number of parents has no automatic merge.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the merge cannot be reconstructed or the file cannot be read;
    /// [`GitError::Run`], [`GitError::Unexpected`], [`GitError::OutputTooLong`] and [`GitError::NotUtf8`].
    pub async fn automatic_merge_file(
        &self,
        merge: &BranchCommit,
        path: &RepoPath,
    ) -> Result<Option<String>, GitError> {
        let [first, second] = merge.parents.as_slice() else {
            return Ok(None);
        };
        let operation = GitOperation::MergeTree;
        let captured = self
            .run(
                operation,
                Reach::Local,
                &[
                    arg("merge-tree"),
                    arg("--write-tree"),
                    arg(first.as_str()),
                    arg(second.as_str()),
                ],
            )
            .await?;
        // Exit 1 is a reconstructed conflict, whose tree holds precisely the text the release resolver must accept.
        match captured.exit {
            ExitReport::Exited { code: 0 | 1 } => {}
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => return Err(failed(operation, &captured)),
        }
        let printed = utf8(operation, whole(operation, &captured.stdout, self.limits)?)?;
        let made = printed.lines().next().ok_or_else(|| GitError::Unexpected {
            operation,
            output: printed.clone(),
        })?;
        let object = format!("{}:{path}", made.trim());
        let operation = GitOperation::Show;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("show"), arg("--end-of-options"), arg(&object)],
            )
            .await?;
        utf8(operation, whole(operation, &captured.stdout, self.limits)?).map(Some)
    }

    /// The text of `path` in `revision`; `None` when the revision has no such file.
    ///
    /// # Errors
    /// [`GitError::Failed`] when `revision` names nothing; [`GitError::Run`], [`GitError::OutputTooLong`] and
    /// [`GitError::NotUtf8`].
    pub async fn file_at(&self, revision: &Revision, path: &RepoPath) -> Result<Option<String>, GitError> {
        let operation = GitOperation::Show;
        if !self.tracks(revision, path).await? {
            return Ok(None);
        }
        let object = format!("{revision}:{path}");
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("show"), arg("--end-of-options"), arg(&object)],
            )
            .await?;
        utf8(operation, whole(operation, &captured.stdout, self.limits)?).map(Some)
    }

    /// Commits what the checkout has changed in `paths`, with `message`: the files written there, and the files
    /// deleted there, are the commit; nothing else is.
    ///
    /// # Errors
    /// [`GitError::EmptyMessage`]; [`GitError::NoPaths`] when `paths` is empty (nothing is staged then);
    /// [`GitError::Failed`] when git refuses (nothing changed in `paths`); [`GitError::Run`] and the errors of
    /// [`Git::rev_parse`].
    pub async fn commit_paths(&self, paths: &[RepoPath], message: &str) -> Result<CommitId, GitError> {
        if message.trim().is_empty() {
            return Err(GitError::EmptyMessage);
        }
        if paths.is_empty() {
            return Err(GitError::NoPaths);
        }
        let specs: Vec<String> = paths.iter().map(literal).collect();
        let mut add = vec![arg("add"), arg("--all"), arg("--")];
        add.extend(specs.iter().map(|spec| arg(spec)));
        self.run_ok(GitOperation::Add, Reach::Local, &add).await?;
        let mut commit = vec![
            arg("commit"),
            arg("--quiet"),
            arg("--no-verify"),
            arg("--only"),
            arg("-m"),
            arg(message),
            arg("--"),
        ];
        commit.extend(specs.iter().map(|spec| arg(spec)));
        self.run_ok(GitOperation::Commit, Reach::Local, &commit).await?;
        self.rev_parse(&Revision::Head).await
    }

    /// Puts `paths` back as `HEAD` has them, in the index and in the tree: what a release that failed midway wrote.
    ///
    /// # Errors
    /// [`GitError::NoPaths`] when `paths` is empty; [`GitError::Failed`] when git refuses; [`GitError::Run`].
    pub async fn restore_paths(&self, paths: &[RepoPath]) -> Result<(), GitError> {
        if paths.is_empty() {
            return Err(GitError::NoPaths);
        }
        let specs: Vec<String> = paths.iter().map(literal).collect();
        let mut restore = vec![
            arg("restore"),
            arg("--source=HEAD"),
            arg("--staged"),
            arg("--worktree"),
            arg("--"),
        ];
        restore.extend(specs.iter().map(|spec| arg(spec)));
        self.run_ok(GitOperation::RestorePaths, Reach::Local, &restore).await?;
        Ok(())
    }

    /// The commits on the first-parent line from `tip` back to `base`, oldest first, each with its subject: how the
    /// harness finds its own release commits on a branch. The commits a merged base brings in are not listed.
    ///
    /// # Errors
    /// [`GitError::Failed`] when a revision names no commit; [`GitError::Run`], [`GitError::OutputTooLong`],
    /// [`GitError::NotUtf8`] and [`GitError::NotACommit`].
    pub async fn subjects_between(&self, base: &CommitId, tip: &CommitId) -> Result<Vec<CommitSubject>, GitError> {
        let operation = GitOperation::Log;
        let range = format!("{base}..{tip}");
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("log"),
                    arg("--first-parent"),
                    arg("--reverse"),
                    arg("--format=%H%x00%P%x00%s%x00"),
                    arg(&range),
                    arg("--"),
                ],
            )
            .await?;
        let printed = utf8(operation, whole(operation, &captured.stdout, self.limits)?)?;
        let mut fields: Vec<&str> = printed.split('\0').collect();
        // What follows the last NUL is the line break git ends the last commit with.
        fields.pop();
        let (records, rest) = fields.as_chunks::<3>();
        if !rest.is_empty() {
            return Err(GitError::Unexpected {
                operation,
                output: rest.concat().chars().take(200).collect(),
            });
        }
        records
            .iter()
            .map(|[id, parents, subject]| {
                let commit = id
                    .trim()
                    .parse()
                    .map_err(|source| GitError::NotACommit { operation, source })?;
                Ok(CommitSubject {
                    commit,
                    parents: parents.split_whitespace().count(),
                    subject: subject.trim().to_owned(),
                })
            })
            .collect()
    }

    /// The paths where the two-parent commit `merge` differs from what git itself merges of its parents: the files whose
    /// conflict was resolved by hand, or that were edited in the merge. A merge that holds exactly git's own result, and
    /// a commit with another number of parents, give none.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git cannot merge the trees of the parents for another reason than a conflict, or a
    /// revision names no commit; [`GitError::Run`], [`GitError::Unexpected`], [`GitError::OutputTooLong`],
    /// [`GitError::NotUtf8`] and [`GitError::NotARepoPath`].
    pub async fn merge_resolved_paths(&self, merge: &BranchCommit) -> Result<Vec<RepoPath>, GitError> {
        let [first, second] = merge.parents.as_slice() else {
            return Ok(Vec::new());
        };
        let operation = GitOperation::MergeTree;
        let captured = self
            .run(
                operation,
                Reach::Local,
                &[
                    arg("merge-tree"),
                    arg("--write-tree"),
                    arg(first.as_str()),
                    arg(second.as_str()),
                ],
            )
            .await?;
        // Git answers 1 when the parents conflict; the tree it wrote then holds the conflict markers, which is what
        // a hand resolution differs from.
        match captured.exit {
            ExitReport::Exited { code: 0 | 1 } => {}
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => return Err(failed(operation, &captured)),
        }
        let printed = utf8(operation, whole(operation, &captured.stdout, self.limits)?)?;
        let Some(made) = printed.lines().next() else {
            return Err(GitError::Unexpected {
                operation,
                output: printed,
            });
        };
        let held = format!("{}^{{tree}}", merge.commit);
        let operation = GitOperation::DiffTree;
        let differing = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("diff-tree"),
                    arg("-r"),
                    arg("-z"),
                    arg("--no-renames"),
                    arg("--name-only"),
                    arg(made.trim()),
                    arg(&held),
                    arg("--"),
                ],
            )
            .await?;
        paths(operation, whole(operation, &differing.stdout, self.limits)?)
    }

    /// The paths `commit` changes against its first parent.
    ///
    /// # Errors
    /// [`GitError::Failed`] when `commit` names nothing; [`GitError::Run`], [`GitError::OutputTooLong`],
    /// [`GitError::NotUtf8`] and [`GitError::NotARepoPath`].
    pub async fn commit_paths_changed(&self, commit: &CommitId) -> Result<Vec<RepoPath>, GitError> {
        let operation = GitOperation::DiffTree;
        let id = commit.to_string();
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("diff-tree"),
                    arg("-r"),
                    arg("-z"),
                    arg("--no-renames"),
                    arg("--root"),
                    arg("--no-commit-id"),
                    arg("--name-only"),
                    arg(&id),
                    arg("--"),
                ],
            )
            .await?;
        paths(operation, whole(operation, &captured.stdout, self.limits)?)
    }

    /// The paths of the checkout a merge left in conflict.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::OutputTooLong`], [`GitError::NotUtf8`] and
    /// [`GitError::NotARepoPath`].
    pub async fn unmerged_paths(&self) -> Result<Vec<RepoPath>, GitError> {
        let operation = GitOperation::Diff;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("diff"), arg("--name-only"), arg("--diff-filter=U"), arg("-z")],
            )
            .await?;
        paths(operation, whole(operation, &captured.stdout, self.limits)?)
    }

    /// Undoes `commit` in a new commit of `message`; a revert that collides is abandoned and leaves the tree as it was.
    ///
    /// # Errors
    /// [`GitError::EmptyMessage`]; [`GitError::Failed`] when git refuses without a conflict; [`GitError::Run`] and the
    /// errors of [`Git::rev_parse`].
    pub async fn revert_commit(&self, commit: &CommitId, message: &str) -> Result<RevertOutcome, GitError> {
        if message.trim().is_empty() {
            return Err(GitError::EmptyMessage);
        }
        let id = commit.to_string();
        let captured = self
            .run(
                GitOperation::Revert,
                Reach::Local,
                &[arg("revert"), arg("--no-commit"), arg("--end-of-options"), arg(&id)],
            )
            .await?;
        if !captured.exit.succeeded() {
            if self.unmerged_paths().await?.is_empty() {
                return Err(failed(GitOperation::Revert, &captured));
            }
            self.run_ok(
                GitOperation::RevertAbort,
                Reach::Local,
                &[arg("revert"), arg("--abort")],
            )
            .await?;
            return Ok(RevertOutcome::Conflicted);
        }
        let committed = self
            .run_ok(
                GitOperation::Commit,
                Reach::Local,
                &[
                    arg("commit"),
                    arg("--quiet"),
                    arg("--no-verify"),
                    arg("-m"),
                    arg(message),
                ],
            )
            .await;
        if let Err(error) = committed {
            // The revert is staged and would stay in the tree: the commit it was for did not happen. The tree was clean
            // when the revert began, so the abandoned revert is the only change a hard reset removes.
            if let Err(cleanup) = self
                .run_ok(
                    GitOperation::ResetHard,
                    Reach::Local,
                    &[arg("reset"), arg("--hard"), arg("--quiet"), arg("HEAD")],
                )
                .await
            {
                tracing::warn!(
                    event = agent_core::log::LogEvent::GitCallFailed.as_str(),
                    reason = %cleanup,
                    "cannot undo a revert whose commit failed"
                );
            }
            return Err(error);
        }
        let head = self.rev_parse(&Revision::Head).await?;
        Ok(RevertOutcome::Reverted { head })
    }

    /// Ends the merge that waits in the tree with the files in `resolved`, which the caller wrote and which hold no
    /// marker: stages them and commits with the message the merge prepared.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git refuses (a path still in conflict, no merge under way); [`GitError::Run`] and
    /// the errors of [`Git::rev_parse`].
    pub async fn conclude_merge(&self, resolved: &[RepoPath]) -> Result<CommitId, GitError> {
        let specs: Vec<String> = resolved.iter().map(literal).collect();
        let mut add = vec![arg("add"), arg("--")];
        add.extend(specs.iter().map(|spec| arg(spec)));
        self.run_ok(GitOperation::Add, Reach::Local, &add).await?;
        self.run_ok(
            GitOperation::Commit,
            Reach::Local,
            &[arg("commit"), arg("--quiet"), arg("--no-verify"), arg("--no-edit")],
        )
        .await?;
        self.rev_parse(&Revision::Head).await
    }
}

/// The pathspec that names exactly `path`: no wildcard of it is a pattern.
fn literal(path: &RepoPath) -> String {
    format!(":(literal){path}")
}

/// The paths of a NUL-separated list that git printed.
fn paths(operation: GitOperation, bytes: &[u8]) -> Result<Vec<RepoPath>, GitError> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| {
            let text = utf8(operation, name)?;
            RepoPath::try_from(text).map_err(|source| GitError::NotARepoPath { operation, source })
        })
        .collect()
}

/// What git printed as text.
fn utf8(operation: GitOperation, bytes: &[u8]) -> Result<String, GitError> {
    String::from_utf8(bytes.to_vec()).map_err(|source| GitError::NotUtf8 { operation, source })
}
