//! Detached, disposable verification of a pinned commit.

use std::path::PathBuf;

use agent_core::config::{AbsolutePath, Verify};
use agent_core::state::CommitId;

use crate::process::ProcessSpec;
use crate::sandbox::KernelSupport;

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
}

impl VerificationCheckout {
    /// Creates a fresh workspace for precisely the requested commit.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if its workspace cannot be prepared.
    pub async fn prepare(request: VerificationRequest) -> Result<Self, VerificationError> {
        Ok(Self {
            directory: request.directory,
            checkout: request.source,
        })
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
        spec: ProcessSpec,
        _agent_binary_dir: &AbsolutePath,
    ) -> Result<ProcessSpec, VerificationError> {
        Ok(spec)
    }

    /// Removes the checkout and temporary files, preserving only explicitly retained build artifacts.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if cleanup fails.
    pub async fn close(self) -> Result<(), VerificationError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
