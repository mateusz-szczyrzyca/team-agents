//! Bounded Git reads for callers with daemon-controlled worktree identities.

use std::path::Path;
use std::time::Duration;

use agent_core::board_done::Worktree;
use agent_core::config::AbsolutePath;
use agent_core::state::{CommitId, GateTree, InvalidCommitId};
use tokio::process::Command;

use super::{BoundaryError, WorktreeGitIdentity};
use crate::process::{CaptureError, CaptureLimits, Captured, ExitReport, capture};

/// Maximum time for one fixed read, including process-group teardown on expiry.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum retained bytes per stream; exceeding either bound refuses the inspection.
const OUTPUT_LIMIT: u64 = 1024 * 1024;

/// Git's built-in empty SHA-1 tree prevents selection of worktree attribute drivers.
const EMPTY_ATTRIBUTES: &str = "--attr-source=4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// A fixed Git operation admitted by the trusted reader.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum ReadOperation {
    /// Resolve HEAD as a commit.
    Head,
    /// Detect tracked and untracked worktree changes.
    Status,
    /// Detect a merge, even when its object is unavailable.
    Merge,
    /// Detect submodule entries without inspecting their writable metadata.
    Gitlinks,
}

impl ReadOperation {
    /// No caller-controlled arguments are admitted.
    fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::Head => &["rev-parse", "--verify", "--end-of-options", "HEAD^{commit}"],
            Self::Status => &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=dirty",
            ],
            Self::Merge => &["rev-parse", "-q", "--verify", "--end-of-options", "MERGE_HEAD"],
            Self::Gitlinks => &["ls-files", "-z", "--format=%(objectmode)"],
        }
    }
}

/// A Git reader whose executable and paths must come from protected daemon startup records.
#[derive(Debug)]
pub struct TrustedGitRead {
    /// Independently recorded worktree binding.
    identity: WorktreeGitIdentity,
    /// Absolute executable selected by the daemon's trusted resolver.
    program: AbsolutePath,
    /// Protected home directory, never the run's inherited home.
    home: AbsolutePath,
}

/// Named trusted inputs required to construct a restricted Git reader.
#[derive(Debug)]
pub struct TrustedGitPaths {
    /// Worktree identity recorded independently of its writable pointer.
    pub identity: WorktreeGitIdentity,
    /// Absolute Git executable selected by trusted startup resolution.
    pub program: AbsolutePath,
    /// Protected home directory.
    pub home: AbsolutePath,
}

/// Why a restricted read could not establish the worktree state.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ReadError {
    /// A submodule cannot be inspected without trusting its writable Git metadata.
    #[error("cannot safely inspect a worktree containing submodules")]
    Gitlink,
    /// The bounded index listing did not contain complete, recognized mode records.
    #[error("invalid trusted git index listing")]
    Index,
    /// Validation rejected the recorded filesystem boundary.
    #[error(transparent)]
    Boundary(#[from] BoundaryError),
    /// The validation worker could not be joined.
    #[error("cannot join git boundary validation")]
    Join(#[source] tokio::task::JoinError),
    /// The bounded child process failed to run.
    #[error("cannot run trusted git {operation:?} read")]
    Capture {
        /// Fixed operation that failed.
        operation: ReadOperation,
        /// Process failure.
        source: CaptureError,
    },
    /// Git returned a failure status.
    #[error("trusted git {operation:?} read failed: {status:?}")]
    Exit {
        /// Fixed operation that failed.
        operation: ReadOperation,
        /// Child's exit status.
        status: ExitReport,
    },
    /// Captured output exceeded its bound.
    #[error("trusted git {operation:?} output exceeded its limit")]
    Truncated {
        /// Fixed operation that exceeded the bound.
        operation: ReadOperation,
    },
    /// A commit response was not UTF-8.
    #[error("invalid git commit encoding")]
    Encoding(#[from] std::string::FromUtf8Error),
    /// A commit response was not an object ID.
    #[error("invalid git commit response")]
    Commit(#[from] InvalidCommitId),
}

impl TrustedGitRead {
    /// Creates an unwired reader from named, independently trusted paths.
    #[must_use]
    pub fn from_paths(paths: TrustedGitPaths) -> Self {
        Self {
            identity: paths.identity,
            program: paths.program,
            home: paths.home,
        }
    }
    /// Creates an unwired reader; callers must protect these paths before using it outside a sandbox.
    #[must_use]
    pub fn new(identity: WorktreeGitIdentity, program: AbsolutePath, home: AbsolutePath) -> Self {
        Self {
            identity,
            program,
            home,
        }
    }

    /// Returns the independently recorded working directory required by the narrow adapter.
    #[must_use]
    pub fn worktree(&self) -> &Path {
        self.identity.worktree.as_path()
    }

    /// Refuses submodules without spawning Git in their writable repositories.
    async fn reject_gitlinks(&self) -> Result<(), ReadError> {
        let output = self.read(ReadOperation::Gitlinks).await?;
        if output.exit != (ExitReport::Exited { code: 0 }) {
            return Err(ReadError::Exit {
                operation: ReadOperation::Gitlinks,
                status: output.exit,
            });
        }
        if output.stdout.bytes.is_empty() {
            return Ok(());
        }
        let records = output.stdout.bytes.strip_suffix(&[0]).ok_or(ReadError::Index)?;
        for mode in records.split(|byte| *byte == 0) {
            match mode {
                b"100644" | b"100755" | b"120000" => {}
                b"160000" => return Err(ReadError::Gitlink),
                _ => return Err(ReadError::Index),
            }
        }
        Ok(())
    }

    /// Reads the task's HEAD without permitting arbitrary revisions or commands.
    ///
    /// # Errors
    /// Returns [`ReadError`] when validation, execution or commit parsing fails.
    pub async fn head(&self) -> Result<CommitId, ReadError> {
        let output = self.read(ReadOperation::Head).await?;
        if output.exit != (ExitReport::Exited { code: 0 }) {
            return Err(ReadError::Exit {
                operation: ReadOperation::Head,
                status: output.exit,
            });
        }
        Ok(String::from_utf8(output.stdout.bytes)?.trim_end_matches('\n').parse()?)
    }

    /// Inspects the commit, working tree and merge state using only fixed read operations.
    ///
    /// # Errors
    /// Returns [`ReadError`] for invalid metadata, unavailable Git or inconclusive output.
    pub async fn inspect(&self) -> Result<Worktree, ReadError> {
        let head = self.head().await?;
        let status = self.read(ReadOperation::Status).await?;
        if status.exit != (ExitReport::Exited { code: 0 }) {
            return Err(ReadError::Exit {
                operation: ReadOperation::Status,
                status: status.exit,
            });
        }
        let merge = self.read(ReadOperation::Merge).await?;
        let merging = match merge.exit {
            ExitReport::Exited { code: 0 } => true,
            ExitReport::Exited { code: 1 } if merge.stdout.bytes.is_empty() && merge.stderr.bytes.is_empty() => false,
            status => {
                return Err(ReadError::Exit {
                    operation: ReadOperation::Merge,
                    status,
                });
            }
        };
        let tree = if status.stdout.bytes.is_empty() && !merging {
            self.reject_gitlinks().await?;
            GateTree::Clean
        } else {
            GateTree::NotClean
        };
        Ok(Worktree::Out { head, tree })
    }

    /// Executes one fixed operation with bounded output and process-group teardown.
    async fn read(&self, operation: ReadOperation) -> Result<Captured, ReadError> {
        let identity = self.identity.clone();
        tokio::task::spawn_blocking(move || identity.validate())
            .await
            .map_err(ReadError::Join)??;
        let mut command = Command::new(self.program.as_path());
        command
            .env_clear()
            .env("HOME", self.home.as_path())
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_COMMON_DIR", self.identity.common.as_path())
            .current_dir("/")
            .arg("--no-pager")
            .arg("--no-optional-locks")
            .arg("--no-replace-objects")
            .arg("--no-lazy-fetch")
            .arg(EMPTY_ATTRIBUTES)
            .arg(format!("--git-dir={}", self.identity.admin.as_path().display()))
            .arg(format!("--work-tree={}", self.identity.worktree.as_path().display()))
            .args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"])
            .args(["-c", "core.attributesFile=/dev/null", "-c", "diff.external="])
            .args(operation.arguments());
        let output = capture(
            command,
            CaptureLimits {
                timeout: READ_TIMEOUT,
                max_bytes: OUTPUT_LIMIT,
            },
        )
        .await
        .map_err(|source| ReadError::Capture { operation, source })?;
        if output.stdout.dropped != 0 || output.stderr.dropped != 0 {
            return Err(ReadError::Truncated { operation });
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests;
