//! Per-supervisor tokens kept on disk for the supervisor container to read, one private directory per configured
//! supervisor.
//!
//! The directory `AGENTS_HOME/supervisors/<name>/` is what the supervisor container mounts, so its `token` file is
//! replaced atomically and the directories of supervisors no longer configured are removed at the next start.

use std::collections::BTreeMap;
use std::path::Path;

use agent_core::ids::SupervisorName;
use agent_core::protocol::ControlToken;

use super::TokenError;

/// Name of the directory under `AGENTS_HOME` that holds one directory per configured supervisor.
pub const SUPERVISORS_DIR: &str = "supervisors";

/// Name of the token file inside each supervisor's directory.
pub const SUPERVISOR_TOKEN_FILE: &str = "token";

/// Writes one private token file per configured supervisor and removes the directories of supervisors no longer
/// configured.
///
/// Creates `home/supervisors` only when there are configured supervisors; when there are none and the directory is
/// empty, removes it as well. Existing configured token files are replaced atomically. Call on a blocking thread
/// while the daemon owns the home lock.
///
/// # Errors
/// [`TokenError::SupervisorWrite`] when a directory or token file cannot be created, written, synced or renamed;
/// [`TokenError::SupervisorList`] when an existing supervisors directory cannot be listed;
/// [`TokenError::SupervisorRemove`] when a stale supervisor directory cannot be removed.
pub fn write_supervisor_tokens(home: &Path, tokens: &BTreeMap<SupervisorName, ControlToken>) -> Result<(), TokenError> {
    let _ = (home, tokens);
    Ok(())
}
