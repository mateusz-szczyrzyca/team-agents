//! Detached, disposable verification of a pinned commit.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{AbsolutePath, EnvName, InvalidValue, Verify};
use agent_core::state::CommitId;

use crate::git::{CommitIdentity, Git, GitError, RemoveMode};
use crate::process::ProcessSpec;
use crate::sandbox::{KernelSupport, SandboxUnavailableError};

/// Inputs resolved by the daemon before checking a commit.
#[derive(Debug)]
pub struct VerificationRequest {
    /// Unique verification directory below `AGENTS_HOME/verify/<task>`.
    pub directory: AbsolutePath,
    /// Repository from which to create a detached worktree.
    pub source: AbsolutePath,
    /// Exact commit to judge, never a later HEAD.
    pub head: CommitId,
    /// Sandbox and retained build cache configuration.
    pub policy: Verify,
    /// Machine test lock, resolved once at daemon startup.
    pub test_lock: AbsolutePath,
    /// Daemon temporary filesystem, separate from `AGENTS_HOME`.
    pub temporary_root: AbsolutePath,
    /// Probed kernel support, injected so refusal is deterministic.
    pub support: KernelSupport,
}

/// Failure preparing, executing or removing a verification checkout.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum VerificationError {
    /// The kernel cannot enforce mandatory verification isolation.
    #[error("sandbox_unavailable: verification requires Landlock; set [verify] sandbox = false to opt out")]
    SandboxUnavailable {
        /// Kernel capability that is missing.
        source: SandboxUnavailableError,
    },
    /// A verification path or environment name could not be represented.
    #[error("invalid verification value")]
    Value {
        /// Validation failure with the offending value.
        source: InvalidValue,
    },
    /// A filesystem path is not representable in the command environment.
    #[error("verification path is not UTF-8: {path:?}")]
    Encoding {
        /// Unrepresentable path.
        path: PathBuf,
    },
    /// A verification path has no parent for its task's retained cache.
    #[error("verification directory has no parent: {path:?}")]
    Parent {
        /// Invalid verification root.
        path: PathBuf,
    },
    /// Git could not create or remove the detached checkout.
    #[error("cannot {operation} verification checkout")]
    Git {
        /// Failed worktree operation.
        operation: &'static str,
        /// Git's failure, preserved for the reporter.
        source: GitError,
    },
    /// The temporary-directory worker could not be joined.
    #[error("cannot join verification temporary-directory worker")]
    Worker {
        /// Runtime task failure.
        source: tokio::task::JoinError,
    },
    /// A filesystem operation failed at the named verification place.
    #[error("cannot {operation} verification path {path:?}")]
    Io {
        /// Failed filesystem operation.
        operation: &'static str,
        /// File or directory involved.
        path: PathBuf,
        /// Operating system failure.
        source: std::io::Error,
    },
}

/// Owned verification workspace, closed after the entire command group has ended.
#[derive(Debug)]
pub struct VerificationCheckout {
    /// Disposable verification root.
    directory: AbsolutePath,
    /// Detached source checkout below the disposable root.
    checkout: AbsolutePath,
    /// Repository that owns the detached worktree registration.
    git: Git,
    /// Independent temporary filesystem directory.
    temporary: AbsolutePath,
    /// Task cache destination when the human enabled retention.
    retained: Option<PathBuf>,
}

impl VerificationCheckout {
    /// Creates a fresh workspace for precisely the requested commit.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if its workspace cannot be prepared.
    pub async fn prepare(request: VerificationRequest) -> Result<Self, VerificationError> {
        let parent = request
            .directory
            .as_path()
            .parent()
            .ok_or_else(|| VerificationError::Parent {
                path: request.directory.as_path().to_owned(),
            })?;
        let checkout = absolute(&request.directory.as_path().join("checkout"))?;
        create_directory(parent).await?;
        tokio::fs::create_dir(request.directory.as_path())
            .await
            .map_err(|source| io("create", request.directory.as_path(), source))?;
        let temporary_root = request.temporary_root;
        let temporary = tokio::task::spawn_blocking(move || {
            tempfile::Builder::new()
                .prefix("agent-verify-")
                .tempdir_in(temporary_root.as_path())
                .map(tempfile::TempDir::keep)
                .map_err(|source| io("create temporary directory in", temporary_root.as_path(), source))
        })
        .await
        .map_err(|source| VerificationError::Worker { source });
        let temporary = match temporary.and_then(std::convert::identity) {
            Ok(path) => absolute(&path)?,
            Err(error) => {
                if let Err(error) = remove_directory(request.directory.as_path()).await {
                    // Preparation is already failing; retain its cause and report cleanup separately.
                    tracing::warn!(%error, "cannot remove failed verification directory");
                }
                return Err(error);
            }
        };
        let git = Git::new(
            request.source,
            CommitIdentity::new("Verification".into(), "verification@example.com".into(), None),
        );
        if let Err(source) = git.worktree_add_detached(&checkout, &request.head).await {
            cleanup_directories(&request.directory, &temporary).await;
            return Err(VerificationError::Git {
                operation: "create",
                source,
            });
        }
        let retained = request.policy.keep_target().then(|| parent.join("kept"));
        let workspace = Self {
            directory: request.directory,
            checkout,
            git,
            temporary,
            retained,
        };
        if let Err(error) = workspace.prepare_caches().await {
            if let Err(cleanup) = workspace.close().await {
                // The initialization failure is the primary error.
                tracing::warn!(%cleanup, "cannot clean failed verification checkout");
            }
            return Err(error);
        }
        Ok(workspace)
    }

    async fn prepare_caches(&self) -> Result<(), VerificationError> {
        let build = self.directory.as_path().join("build");
        if let Some(retained) = &self.retained {
            match tokio::fs::rename(retained, &build).await {
                Ok(()) => {}
                // A task's first verification has no retained build directory.
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(io("restore retained build directory", retained, source)),
            }
        }
        for path in self.environment_paths() {
            create_directory(&path.1).await?;
        }
        Ok(())
    }

    fn environment_paths(&self) -> [(&'static str, PathBuf); 6] {
        let root = self.directory.as_path();
        [
            ("CARGO_TARGET_DIR", root.join("build/target")),
            ("CARGO_HOME", root.join("build/cargo-home")),
            ("GOCACHE", root.join("go-cache")),
            ("GOPATH", root.join("go-path")),
            ("XDG_CACHE_HOME", root.join("xdg-cache")),
            ("TMPDIR", self.temporary.as_path().to_owned()),
        ]
    }

    /// Source tree in which verification runs.
    #[must_use]
    pub const fn checkout(&self) -> &AbsolutePath {
        &self.checkout
    }

    /// Disposable root, including the source checkout and build caches.
    #[must_use]
    pub const fn directory(&self) -> &AbsolutePath {
        &self.directory
    }

    /// Applies verification directories and the sandbox wrapper to a command.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if a path or sandbox specification is invalid.
    pub fn process_spec(
        &self,
        mut spec: ProcessSpec,
        _agent_binary_dir: &AbsolutePath,
    ) -> Result<ProcessSpec, VerificationError> {
        spec.working_dir = self.checkout.clone();
        for (name, path) in self.environment_paths() {
            let name = EnvName::from_str(name).map_err(|source| VerificationError::Value { source })?;
            spec.env.insert(name, path_text(&path)?.to_owned());
        }
        Ok(spec)
    }

    /// Removes the checkout and temporary files, preserving only explicitly retained build artifacts.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if cleanup fails.
    pub async fn close(self) -> Result<(), VerificationError> {
        let mut failure = None;
        if let Some(retained) = &self.retained
            && let Err(source) = tokio::fs::rename(self.directory.as_path().join("build"), retained).await
        {
            record_cleanup(&mut failure, io("retain build directory", retained, source));
        }
        if let Err(source) = self.git.worktree_remove(&self.checkout, RemoveMode::Force).await {
            record_cleanup(
                &mut failure,
                VerificationError::Git {
                    operation: "remove",
                    source,
                },
            );
        }
        for path in [self.directory.as_path(), self.temporary.as_path()] {
            if let Err(error) = remove_directory(path).await {
                record_cleanup(&mut failure, error);
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

fn record_cleanup(failure: &mut Option<VerificationError>, error: VerificationError) {
    if failure.is_some() {
        // Cleanup continues after a failure so other temporary places are not left behind.
        tracing::warn!(%error, "verification cleanup also failed");
    } else {
        *failure = Some(error);
    }
}

async fn cleanup_directories(directory: &AbsolutePath, temporary: &AbsolutePath) {
    for path in [directory.as_path(), temporary.as_path()] {
        if let Err(error) = remove_directory(path).await {
            // A checkout creation error is already being returned to the caller.
            tracing::warn!(%error, "cannot clean failed verification preparation");
        }
    }
}

fn io(operation: &'static str, path: &Path, source: std::io::Error) -> VerificationError {
    VerificationError::Io {
        operation,
        path: path.to_owned(),
        source,
    }
}

fn path_text(path: &Path) -> Result<&str, VerificationError> {
    path.to_str()
        .ok_or_else(|| VerificationError::Encoding { path: path.to_owned() })
}

fn absolute(path: &Path) -> Result<AbsolutePath, VerificationError> {
    AbsolutePath::from_str(path_text(path)?).map_err(|source| VerificationError::Value { source })
}

async fn create_directory(path: &Path) -> Result<(), VerificationError> {
    tokio::fs::create_dir_all(path)
        .await
        .map_err(|source| io("create directory", path, source))
}

async fn remove_directory(path: &Path) -> Result<(), VerificationError> {
    tokio::fs::remove_dir_all(path)
        .await
        .map_err(|source| io("remove directory", path, source))
}

#[cfg(test)]
mod tests;
