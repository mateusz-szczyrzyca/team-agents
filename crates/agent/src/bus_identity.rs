//! Protected worktree identities captured only when the daemon creates a checkout.

use agent_core::config::AbsolutePath;
use agent_runtime::git::trusted::reads::{TrustedGitPaths, TrustedGitRead};
use agent_runtime::git::trusted::{BoundaryError, WorktreeGitIdentity, WorktreeGitPaths};
use agent_runtime::store::Home;

use std::io;
use std::path::{Component, Path, PathBuf};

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

/// Paths saved before the first run can change the new checkout.
struct Record {
    /// Freshly created checkout.
    worktree: AbsolutePath,
    /// Admin directory selected by worktree creation.
    admin: AbsolutePath,
    /// Independently recorded repository metadata.
    common: AbsolutePath,
}

/// A record key is derived only from a checkout below the daemon's worktrees directory.
fn record_path(home: &Home, worktree: &Path) -> Result<PathBuf, IdentityError> {
    let relative = worktree.strip_prefix(home.worktrees_dir()).map_err(io::Error::other)?;
    if relative.components().count() != 2 || relative.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid protected worktree key").into());
    }
    Ok(home
        .root()
        .join("bus-host/identity")
        .join(relative)
        .with_extension("json"))
}

/// Converts a filesystem path without discarding its validation error.
fn absolute(path: &Path) -> Result<AbsolutePath, IdentityError> {
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 identity"))?;
    text.parse()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error).into())
}

/// Spells a path under the daemon's home with the home itself resolved. The home may be reached through a link the
/// operator chose; a link inside the checkout stays refused by the contained readers.
fn resolved(home: &Home, path: &Path) -> Result<PathBuf, IdentityError> {
    let relative = path.strip_prefix(home.root()).map_err(io::Error::other)?;
    Ok(home.root().canonicalize()?.join(relative))
}

/// Records a newly created worktree before any agent can change its pointer.
pub(crate) fn capture(home: &Home, worktree: &Path) -> Result<(), IdentityError> {
    let path = resolved(home, &record_path(home, worktree)?)?;
    let checkout = resolved(home, worktree)?;
    let read = crate::commands::delegation_check::read_contained_plan;
    let pointer = String::from_utf8(read(&checkout.join(".git"))?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let target = pointer
        .trim_end()
        .strip_prefix("gitdir: ")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid new worktree pointer"))?;
    let admin = checkout.join(target).canonicalize()?;
    let common = String::from_utf8(read(&admin.join("commondir"))?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let record = Record {
        worktree: absolute(&checkout)?,
        admin: absolute(&admin)?,
        common: absolute(&admin.join(common.trim_end()).canonicalize()?)?,
    };
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("identity has no parent"))?;
    std::fs::create_dir_all(parent)?;
    std::fs::write(
        path,
        serde_json::to_vec(&serde_json::json!({
            "worktree": record.worktree, "admin": record.admin, "common": record.common,
        }))?,
    )?;
    Ok(())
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
    let record_file = resolved(home, &record_path(home, worktree)?)?;
    let mut fields: std::collections::BTreeMap<String, AbsolutePath> =
        serde_json::from_slice(&crate::commands::delegation_check::read_contained_plan(&record_file)?)?;
    let mut field = |key| {
        fields
            .remove(key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "incomplete protected identity"))
    };
    let record = Record {
        worktree: field("worktree")?,
        admin: field("admin")?,
        common: field("common")?,
    };
    let checkout = resolved(home, worktree)?;
    if record.worktree.as_path() != checkout {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "worktree record mismatch").into());
    }
    let identity = WorktreeGitIdentity::from_paths(WorktreeGitPaths {
        worktree: record.worktree,
        admin: record.admin,
        common: record.common,
    });
    identity.validate()?;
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
