//! The mark of the reminder of a run: a file in the run's directory, made before the reminder is put on the bus and
//! taken away only on a retryable failure (a bus outage, rendering or recipient failure); a reminder the bus refused on
//! domain grounds keeps its mark and is never tried again, so that a restart of the daemon, which forgets what it put
//! on the bus, never sends or logs the same reminder a second time.

use std::path::PathBuf;

use agent_core::ids::{RunId, TaskId};
use agent_runtime::store::Home;

#[cfg(test)]
mod tests;

/// The name of the file in a run's directory that says its reminder of Serena was put on the bus or refused on domain grounds.
const MARK_FILE: &str = "serena-reminder-told";

/// Why the mark of a reminder cannot be read or written.
#[derive(Debug, thiserror::Error)]
pub(crate) enum MarkError {
    /// The directory of the run cannot be asked whether the mark is there.
    #[error("cannot look for the mark of the reminder of Serena at {path:?}")]
    Look {
        /// The file that was looked for.
        path: PathBuf,
        /// What the file system refused.
        source: std::io::Error,
    },
    /// The mark cannot be written.
    #[error("cannot write the mark of the reminder of Serena at {path:?}")]
    Write {
        /// The file that was to be written.
        path: PathBuf,
        /// What the file system refused.
        source: std::io::Error,
    },
    /// The mark of a reminder after a retryable failure cannot be taken away.
    #[error("cannot take away the mark of the reminder of Serena at {path:?}")]
    Release {
        /// The file that was to be removed.
        path: PathBuf,
        /// What the file system refused.
        source: std::io::Error,
    },
}

/// What claiming the reminder of a run came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Claim {
    /// The mark was made by this claim: the reminder is the claimer's to put on the bus.
    Taken,
    /// The mark was there before: the reminder was claimed, and it is not put on the bus again.
    AlreadyTold,
}

/// The file that is the mark of the reminder of `run` of `task`.
fn mark_file(home: &Home, task: &TaskId, run: &RunId) -> PathBuf {
    home.run_dir(task, run).join(MARK_FILE)
}

/// Whether the reminder of `run` of `task` was already put on the bus or refused on domain grounds: the mark is there.
///
/// # Errors
/// [`MarkError::Look`] when the file system cannot say.
pub(crate) async fn is_told(home: &Home, task: &TaskId, run: &RunId) -> Result<bool, MarkError> {
    let path = mark_file(home, task, run);
    tokio::fs::try_exists(&path)
        .await
        .map_err(|source| MarkError::Look { path, source })
}

/// Claims the reminder of `run` of `task`: makes its mark, atomically, before the reminder is put on the bus. A reminder
/// goes out at most once per session, so a claim whose bus call never came back (a crash between the two) is not
/// retried: the reminder is lost, never sent twice.
///
/// # Errors
/// [`MarkError::Write`] when the mark cannot be made: the run's directory is gone, or the disk refuses.
pub(crate) async fn claim(home: &Home, task: &TaskId, run: &RunId) -> Result<Claim, MarkError> {
    let path = mark_file(home, task, run);
    match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await
    {
        Ok(_) => Ok(Claim::Taken),
        Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => Ok(Claim::AlreadyTold),
        Err(source) => Err(MarkError::Write { path, source }),
    }
}

/// Takes the mark of `run` of `task` away after a retryable failure (not a domain refusal), so that the reminder can be
/// tried again.
///
/// # Errors
/// [`MarkError::Release`] when the mark cannot be removed: the reminder is then not tried again.
pub(crate) async fn release(home: &Home, task: &TaskId, run: &RunId) -> Result<(), MarkError> {
    let path = mark_file(home, task, run);
    tokio::fs::remove_file(&path)
        .await
        .map_err(|source| MarkError::Release { path, source })
}
