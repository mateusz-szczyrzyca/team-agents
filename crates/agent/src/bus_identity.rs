//! Protected worktree identities captured only when the daemon creates a checkout.

use agent_core::config::AbsolutePath;
use agent_runtime::git::trusted::BoundaryError;
use agent_runtime::git::trusted::reads::{TrustedGitPaths, TrustedGitRead};
use agent_runtime::store::Home;

use std::io;
use std::path::Path;

/// Why a protected creation record could not be established or read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum IdentityError {
    /// A contained file or directory cannot be accessed.
    #[error("cannot access protected hosted-bus identity")]
    File(#[from] io::Error),
    /// The protected record cannot be decoded.
    #[error("invalid protected hosted-bus identity")]
    Record(#[from] serde_json::Error),
    /// Independently recorded metadata was replaced.
    #[error(transparent)]
    Boundary(#[from] BoundaryError),
    /// A restricted Git query failed.
    #[error(transparent)]
    Adapter(#[from] crate::commands::board_done_check::trusted::AdapterError),
}

#[cfg(test)]
use agent_runtime::git::identity::record_path;

/// Converts the shared store errors without changing the bus adapter's contract.
fn identity_error(error: agent_runtime::git::identity::IdentityError) -> IdentityError {
    use agent_runtime::git::identity::IdentityError as Shared;
    match error {
        Shared::File(source) => IdentityError::File(source),
        Shared::Record(source) => IdentityError::Record(source),
        Shared::Boundary(source) => IdentityError::Boundary(source),
    }
}

/// Converts a filesystem path without discarding its validation error.
fn absolute(path: &Path) -> Result<AbsolutePath, IdentityError> {
    path.to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 identity"))?
        .parse()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error).into())
}

/// Records a newly created worktree before any agent can change its pointer.
pub(crate) fn capture(home: &Home, worktree: &Path) -> Result<(), IdentityError> {
    agent_runtime::git::identity::capture(home, worktree).map_err(identity_error)
}

/// Creation failure leaves no usable bus; launch reports the missing record and continues without it.
pub(crate) fn record_created(home: &Home, worktree: &Path) {
    if let Err(error) = capture(home, worktree) {
        tracing::warn!(event = agent_core::log::LogEvent::GitCallFailed.as_str(),
            error = %agent_runtime::process::error_chain(&error), worktree = %worktree.display(),
            "cannot record the new worktree's hosted-bus identity");
    }
}

/// Loads an independently recorded identity, never repairing one from mutable metadata.
pub(crate) fn load(home: &Home, worktree: &Path) -> Result<TrustedGitRead, IdentityError> {
    let identity = agent_runtime::git::identity::load(home, worktree).map_err(identity_error)?;
    Ok(TrustedGitRead::from_paths(TrustedGitPaths {
        identity,
        program: absolute(Path::new("/usr/bin/git"))?,
        home: absolute(&home.root().canonicalize()?)?,
    }))
}

#[cfg(test)]
mod tests;

/// Exact Git arguments accepted by the hidden capability adapter.
#[derive(Debug, clap::Args)]
pub(crate) struct HeadArgs {
    /// Arguments are validated as one complete query before any Git process starts.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    arguments: Vec<std::ffi::OsString>,
}

/// Executes the bus capability query from an independently recorded checkout.
pub(crate) async fn head(
    home: &Home,
    cwd: &Path,
    args: &HeadArgs,
    out: &mut impl std::io::Write,
) -> Result<(), IdentityError> {
    let reader = load(home, cwd)?;
    let mut arguments = vec!["rev-parse".into()];
    arguments.extend(args.arguments.iter().cloned());
    crate::commands::board_done_check::trusted::head_adapter(&reader, cwd, &arguments, out).await?;
    Ok(())
}
