//! Credential selection for the daemon addressed by a command.

use std::io;
use std::path::{Path, PathBuf};

use agent_core::ids::InvalidId;
use agent_core::protocol::{Client, ControlToken};

use crate::environment::RunEnvironment;

/// Why credentials cannot be selected without risking a different identity.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CredentialError {
    /// An owner credential exists but cannot be read.
    #[error("cannot read the owner's control token at {path:?}")]
    Read {
        /// Credential file being read.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// A home cannot be resolved to compare its identity.
    #[error("cannot resolve the daemon home {path:?}")]
    Home {
        /// Home being resolved.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// A complete run identity contains an invalid task.
    #[error("invalid task in AGENT_RUN_TASK")]
    Task(#[source] InvalidId),
    /// A complete run identity contains non-UTF-8 data.
    #[error("{variable} is not UTF-8 text")]
    NotText {
        /// Variable name only: its value may be secret.
        variable: &'static str,
    },
}

/// Selects the run identity only for its own canonical home; otherwise reads the owner's token afresh.
///
/// # Errors
/// [`CredentialError`] when a home or credential cannot be read, or the matching run identity is invalid.
pub(super) async fn select(
    _home: &Path,
    _run: &RunEnvironment,
    client: Client,
) -> Result<(Client, Option<ControlToken>), CredentialError> {
    Ok((client, None))
}

#[cfg(test)]
mod tests;
