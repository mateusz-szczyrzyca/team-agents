//! Protected worktree identities captured only when the daemon creates a checkout.

use agent_runtime::git::trusted::reads::TrustedGitRead;
use agent_runtime::store::Home;
use std::io;
use std::path::Path;

/// Why a protected creation record could not be established or read.
#[derive(Debug, thiserror::Error)]
#[error("cannot establish protected hosted-bus identity")]
pub(crate) struct IdentityError(#[source] io::Error);

/// Records a newly created worktree before any agent can change its pointer.
pub(crate) fn capture(_home: &Home, _worktree: &Path) -> Result<(), IdentityError> {
    Err(IdentityError(io::Error::other("not recorded")))
}

/// Loads an independently recorded identity, never repairing one from mutable metadata.
pub(crate) fn load(_home: &Home, _worktree: &Path) -> Result<TrustedGitRead, IdentityError> {
    Err(IdentityError(io::Error::other("not recorded")))
}

#[cfg(test)]
mod tests;
