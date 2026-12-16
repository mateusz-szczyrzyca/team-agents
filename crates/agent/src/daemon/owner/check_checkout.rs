//! The verification checkouts the checks of a task are judged in: the commit a check judges, in a directory of the
//! daemon's own, never the live worktree an agent writes.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{AbsolutePath, InvalidValue, Verify};
use agent_core::ids::TaskId;
use agent_core::state::CommitId;
use agent_runtime::git::{CommitIdentity, Git, GitError, Revision, TreeState};
use agent_runtime::process::error_chain;
use agent_runtime::sandbox::{KernelSupport, probe_kernel};
use agent_runtime::store::Home;
use agent_runtime::verification::{VerificationCheckout, VerificationError, VerificationRequest};

/// Why a check's verification checkout could not be made, or its commit read.
#[derive(Debug, thiserror::Error)]
pub(super) enum JudgedCheckoutError {
    /// A path of the daemon is not UTF-8, so the verification environment cannot name it.
    #[error("path is not UTF-8: {path:?}")]
    NotUtf8 {
        /// The path that cannot be named.
        path: PathBuf,
    },
    /// A path of the daemon is not an absolute path.
    #[error("path is not absolute: {path:?}")]
    NotAbsolute {
        /// The relative path.
        path: PathBuf,
        /// Why the path is not absolute.
        #[source]
        source: InvalidValue,
    },
    /// Git could not say which commit the worktree holds, or what it changed.
    #[error("cannot read the commit and the changes of the worktree {worktree:?}")]
    Git {
        /// The worktree that was read.
        worktree: PathBuf,
        /// Git's failure.
        #[source]
        source: GitError,
    },
    /// The verification checkout of the commit could not be prepared.
    #[error("cannot prepare the verification checkout of the commit")]
    Checkout {
        /// Why the checkout could not be prepared.
        #[source]
        source: VerificationError,
    },
    /// Every directory number is already occupied.
    #[error("no unused verification checkout directory remains for task {task}")]
    DirectoryNamesExhausted {
        /// The task whose directory numbers were exhausted.
        task: TaskId,
    },
}

/// What every check checkout is made with: the `[verify]` policy, the machine test lock and the daemon's home. The
/// owner reads them when it starts a check, so that a check and the gate use the same policy.
#[derive(Debug)]
pub(super) struct CheckoutSettings {
    /// The `[verify]` policy: whether the sandbox applies, and whether the build cache is kept.
    policy: Verify,
    /// The machine test lock, the file `tools/test-lock.sh` takes.
    test_lock: AbsolutePath,
    /// The daemon's home; the checkouts are made below its `verify` directory.
    home: AbsolutePath,
    /// Kernel capabilities used to decide whether verification can be confined before preparing a checkout.
    support: KernelSupport,
}

impl CheckoutSettings {
    /// The settings of a daemon whose home is `home` and whose test lock is `test_lock`.
    ///
    /// # Errors
    /// [`JudgedCheckoutError::NotUtf8`] or [`JudgedCheckoutError::NotAbsolute`] when the test lock path is not an
    /// absolute UTF-8 path.
    pub(super) fn new(policy: Verify, test_lock: &Path, home: &AbsolutePath) -> Result<Self, JudgedCheckoutError> {
        Self::with_support(policy, test_lock, home, probe_kernel())
    }

    /// The same settings with a supplied kernel capability snapshot, so callers can retain the decision's inputs.
    ///
    /// # Errors
    /// [`JudgedCheckoutError::NotUtf8`] or [`JudgedCheckoutError::NotAbsolute`] when the test lock path is unusable.
    pub(super) fn with_support(
        policy: Verify,
        test_lock: &Path,
        home: &AbsolutePath,
        support: KernelSupport,
    ) -> Result<Self, JudgedCheckoutError> {
        Ok(Self {
            policy,
            test_lock: absolute(test_lock)?,
            home: home.clone(),
            support,
        })
    }

    /// The daemon home derived from these checkout settings.
    pub(super) fn home(&self) -> Home {
        Home::new(&self.home)
    }
}

/// A verification checkout of the commit a check judges, and the note of what the live worktree changed and the commit
/// does not hold.
#[derive(Debug)]
pub(super) struct JudgedCheckout {
    /// The checkout of the judged commit; closed by [`JudgedCheckout::close`].
    checkout: VerificationCheckout,
    /// The daemon-resolved directory containing the sandbox wrapper.
    agent_binary_dir: AbsolutePath,
    /// The note for each judgement when the worktree had changes: the paths named, and that they were not judged. `None`
    /// when the worktree was clean.
    not_judged: Option<String>,
}

impl JudgedCheckout {
    /// The checkout of the judged commit, where the check runs.
    pub(super) const fn checkout(&self) -> &VerificationCheckout {
        &self.checkout
    }

    /// The daemon-resolved directory containing the sandbox wrapper.
    pub(super) const fn agent_binary_dir(&self) -> &AbsolutePath {
        &self.agent_binary_dir
    }

    /// The note the judgements of this checkout carry, when the worktree had changes the commit does not hold.
    pub(super) fn not_judged(&self) -> Option<&str> {
        self.not_judged.as_deref()
    }

    /// Removes the checkout. A failure is logged: the judgements are already decided by then.
    pub(super) async fn close(self) {
        close_checkout(self.checkout).await;
    }
}

/// Removes a check's checkout and its temporary files. The judgements do not depend on it, so a failure is logged
/// rather than returned.
pub(super) async fn close_checkout(checkout: VerificationCheckout) {
    if let Err(error) = checkout.close().await {
        tracing::warn!(error = %error_chain(&error), "cannot remove the verification checkout of a check");
    }
}

/// The checkout of the commit the worktree at `worktree` holds now, for a check of `task`, with the paths its changes
/// name that the commit does not hold, read and prepared through the bound `git` handle.
///
/// # Errors
/// [`JudgedCheckoutError`] when the worktree cannot be read or its checkout cannot be prepared.
pub(super) async fn judge_worktree_with_git(
    settings: &CheckoutSettings,
    task: &TaskId,
    worktree: &AbsolutePath,
    git: &Git,
    home: &Home,
    agent_binary_dir: &AbsolutePath,
) -> Result<JudgedCheckout, JudgedCheckoutError> {
    let head = git
        .rev_parse(&Revision::Head)
        .await
        .map_err(|source| JudgedCheckoutError::Git {
            worktree: worktree.as_path().to_path_buf(),
            source,
        })?;
    let tree = git.tree_state().await.map_err(|source| JudgedCheckoutError::Git {
        worktree: worktree.as_path().to_path_buf(),
        source,
    })?;
    let checkout =
        checkout_of_commit_with_git(settings, task, task, worktree.as_path(), git.clone(), home, &head).await?;
    let not_judged = match tree {
        TreeState::Clean => None,
        TreeState::Dirty(entries) => {
            let paths: Vec<String> = entries.iter().map(|entry| entry.path.display().to_string()).collect();
            Some(format!("uncommitted, not judged: {}; commit them", paths.join(", ")))
        }
    };
    Ok(JudgedCheckout {
        checkout,
        agent_binary_dir: agent_binary_dir.clone(),
        not_judged,
    })
}

/// The checkout of `head`, a commit of the repository of `source`, for a check of `task`: a detached worktree below the
/// daemon's `verify/<task>` directory, prepared through `git` and with its protected identity recorded under `home`.
/// Its build directory is the task's warm one, `verify/check-build/<warm_task>`, shared by the checks of that task.
///
/// # Errors
/// [`JudgedCheckoutError`] when a path cannot be named or the checkout cannot be prepared.
pub(super) async fn checkout_of_commit_with_git(
    settings: &CheckoutSettings,
    task: &TaskId,
    warm_task: &TaskId,
    source: &Path,
    git: Git,
    home: &Home,
    head: &CommitId,
) -> Result<VerificationCheckout, JudgedCheckoutError> {
    for number in 0_u64..u64::MAX {
        let directory = settings
            .home
            .as_path()
            .join("verify")
            .join(task.as_str())
            .join(format!("check-{}-{number}", std::process::id()));
        let request = VerificationRequest {
            directory: absolute(&directory)?,
            source: absolute(source)?,
            head: head.clone(),
            policy: settings.policy,
            test_lock: settings.test_lock.clone(),
            temporary_root: absolute(&std::env::temp_dir())?,
            support: settings.support,
        };
        let warm = absolute(&home.check_build_dir(warm_task))?;
        // Boxed: the preparation future is large, and the owner's futures that await a check hold it (large_futures).
        match Box::pin(VerificationCheckout::prepare_with_git_warm(
            request,
            git.clone(),
            home,
            warm,
        ))
        .await
        {
            Ok(checkout) => return Ok(checkout),
            Err(VerificationError::Io {
                operation: "create",
                path,
                source,
            }) if path == directory && source.kind() == std::io::ErrorKind::AlreadyExists => {
                // Exclusive directory creation arbitrates concurrent checks and skips leftovers across restarts,
                // including containers that reuse the same daemon PID.
            }
            Err(source) => return Err(JudgedCheckoutError::Checkout { source }),
        }
    }
    Err(JudgedCheckoutError::DirectoryNamesExhausted { task: task.clone() })
}

/// The commit identity used for read-only verification checkout Git operations.
pub(super) fn verification_identity() -> CommitIdentity {
    CommitIdentity::new("Verification".into(), "verification@example.com".into(), None)
}

/// Test-only helper for standalone non-task repositories in `check_checkout::tests`.
#[cfg(test)]
async fn judge_worktree(
    settings: &CheckoutSettings,
    task: &TaskId,
    worktree: &AbsolutePath,
    agent_binary_dir: &AbsolutePath,
) -> Result<JudgedCheckout, JudgedCheckoutError> {
    let git = git_at(worktree.clone());
    let home = Home::new(&settings.home);
    judge_worktree_with_git(settings, task, worktree, &git, &home, agent_binary_dir).await
}

/// Test-only helper for standalone non-task repositories in `check_checkout::tests`.
#[cfg(test)]
async fn checkout_of_commit(
    settings: &CheckoutSettings,
    task: &TaskId,
    source: &Path,
    head: &CommitId,
) -> Result<VerificationCheckout, JudgedCheckoutError> {
    let git = git_at(absolute(source)?);
    let home = Home::new(&settings.home);
    checkout_of_commit_with_git(settings, task, task, source, git, &home, head).await
}

/// The git of a standalone non-task repository in `check_checkout::tests`.
#[cfg(test)]
fn git_at(worktree: AbsolutePath) -> Git {
    Git::new(worktree, verification_identity())
}

/// Validates a daemon path for the verification environment: UTF-8 and absolute.
fn absolute(path: &Path) -> Result<AbsolutePath, JudgedCheckoutError> {
    let text = path.to_str().ok_or_else(|| JudgedCheckoutError::NotUtf8 {
        path: path.to_path_buf(),
    })?;
    AbsolutePath::from_str(text).map_err(|source| JudgedCheckoutError::NotAbsolute {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests;
