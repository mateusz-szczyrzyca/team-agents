//! Credential selection for the daemon addressed by a command.

use std::io;
use std::path::{Path, PathBuf};

use agent_core::ids::InvalidId;
use agent_core::protocol::{Client, ControlToken};

use tokio::io::AsyncReadExt;

use agent_runtime::store::{SUPERVISOR_SOCKET_DIR, SUPERVISOR_SOCKET_FILE};

use crate::environment::{RUN_TASK_VARIABLE, RUN_TOKEN_VARIABLE, RunEnvironment};

/// Maximum token-file size in bytes; a daemon-generated hex credential needs only 64.
const MAX_TOKEN_BYTES: u16 = 4096;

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
    /// A supervisor's credential cannot be read from its directory, or is not a credential.
    #[error("cannot read the supervisor's credential in {dir:?}")]
    Supervisor {
        /// The directory the environment names.
        dir: PathBuf,
        /// Filesystem failure; kept as the cause of the error.
        source: io::Error,
    },
}

/// The name of the credential file in a supervisor's directory.
const SUPERVISOR_TOKEN_FILE: &str = "token";

/// Selects the run identity only for its own canonical home; otherwise reads the owner's token afresh.
///
/// A process whose environment names [`SUPERVISOR_DIR_VARIABLE`] is a supervisor's client: it presents the
/// credential of the directory, on the supervisors' socket, and is never a run or the owner of the daemon.
///
/// # Errors
/// [`CredentialError`] when a home or credential cannot be read, or the matching run identity is invalid.
pub(super) async fn select(
    home: &Path,
    run: &RunEnvironment,
    client: Client,
) -> Result<(Client, Option<ControlToken>), CredentialError> {
    if let Some(dir) = &run.supervisor {
        let token = read_supervisor_token(dir).await?;
        return Ok((client, Some(ControlToken::new(token))));
    }
    if let (Some(task), Some(token), Some(run_home)) = (&run.task, &run.token, &run.home)
        && canonical_home(home).await? == canonical_home(run_home).await?
    {
        let task = task
            .to_str()
            .ok_or(CredentialError::NotText {
                variable: RUN_TASK_VARIABLE,
            })?
            .parse()
            .map_err(CredentialError::Task)?;
        let token = token.to_str().ok_or(CredentialError::NotText {
            variable: RUN_TOKEN_VARIABLE,
        })?;
        return Ok((Client::Run { task }, Some(ControlToken::new(token.to_owned()))));
    }
    Ok((client, owner_token(home).await?))
}

/// The socket the supervisor's client reaches its daemon on: `supervisor.sock` in the home that carries the
/// supervisor's directory, that is two levels above it (`supervisors/NAME`).
///
/// The supervisor's container mounts its own directory and the home's `supervisor-socket` at their places in the
/// same layout, so the socket is a sibling of the supervisor's parents; a directory with fewer than two parents
/// leaves the socket beside it.
#[must_use]
pub(crate) fn supervisor_socket_path(supervisor: &Path) -> PathBuf {
    let root = supervisor
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap_or(supervisor);
    root.join(SUPERVISOR_SOCKET_DIR).join(SUPERVISOR_SOCKET_FILE)
}

/// Whether the captured run identity belongs to the daemon at `home`.
///
/// # Errors
/// [`CredentialError::Home`] when either home cannot be resolved.
pub(super) async fn is_run(home: &Path, run: &RunEnvironment) -> Result<bool, CredentialError> {
    if run.supervisor.is_some() {
        // A supervisor's client is not a run: the supervisors' socket takes its own conversation.
        return Ok(false);
    }
    let (Some(_), Some(_), Some(run_home)) = (&run.task, &run.token, &run.home) else {
        return Ok(false);
    };
    Ok(canonical_home(home).await? == canonical_home(run_home).await?)
}

/// Resolves directory aliases before deciding which daemon a run belongs to.
async fn canonical_home(path: &Path) -> Result<PathBuf, CredentialError> {
    tokio::fs::canonicalize(path)
        .await
        .map_err(|source| CredentialError::Home {
            path: path.to_owned(),
            source,
        })
}

/// Reads the credential of the supervisor whose `dir` is mounted into its container.
///
/// # Errors
/// [`CredentialError::Supervisor`] when the token file cannot be read or exceeds [`MAX_TOKEN_BYTES`].
async fn read_supervisor_token(dir: &Path) -> Result<String, CredentialError> {
    let path = dir.join(SUPERVISOR_TOKEN_FILE);
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(source) => {
            return Err(CredentialError::Supervisor {
                dir: dir.to_owned(),
                source,
            });
        }
    };
    let mut value = String::new();
    file.take(u64::from(MAX_TOKEN_BYTES).saturating_add(1))
        .read_to_string(&mut value)
        .await
        .map_err(|source| CredentialError::Supervisor {
            dir: dir.to_owned(),
            source,
        })?;
    if value.len() > usize::from(MAX_TOKEN_BYTES) {
        return Err(CredentialError::Supervisor {
            dir: dir.to_owned(),
            source: io::Error::new(io::ErrorKind::InvalidData, "the supervisor's token exceeds 4096 bytes"),
        });
    }
    Ok(value)
}

/// Reads the current owner's credential; absence is the legacy-daemon compatibility path.
async fn owner_token(home: &Path) -> Result<Option<ControlToken>, CredentialError> {
    let path = home.join("control.token");
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(CredentialError::Read { path, source }),
    };
    let mut value = String::new();
    file.take(u64::from(MAX_TOKEN_BYTES).saturating_add(1))
        .read_to_string(&mut value)
        .await
        .map_err(|source| CredentialError::Read {
            path: path.clone(),
            source,
        })?;
    if value.len() > usize::from(MAX_TOKEN_BYTES) {
        return Err(CredentialError::Read {
            path,
            source: io::Error::new(io::ErrorKind::InvalidData, "control token exceeds 4096 bytes"),
        });
    }
    Ok(Some(ControlToken::new(value)))
}

#[cfg(test)]
mod tests;
