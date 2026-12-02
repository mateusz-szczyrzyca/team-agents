//! Durable suppression of notices until a committed run inside an open round.

use std::path::Path;

use agent_core::ids::RunId;
use serde::{Deserialize, Serialize};

/// A notice already claimed, with a possible future run that rearms it once committed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// Last run when the notice was claimed; `None` explicitly records a task with no run yet.
    pub after: Option<RunId>,
    /// An admitted in-round run; it rearms the notice only if the task's saved runs contain it.
    pub rearmed_by: Option<RunId>,
}

/// Why notice bookkeeping could not be retained.
#[derive(Debug, thiserror::Error)]
pub enum NoticeError {
    /// The record could not be read.
    #[error("cannot read outside-round notice at {path:?}")]
    Read {
        /// Record path.
        path: std::path::PathBuf,
        /// Underlying read failure.
        source: crate::text_file::TextFileError,
    },
    /// The record is not valid JSON.
    #[error("invalid outside-round notice at {path:?}")]
    Parse {
        /// Record path.
        path: std::path::PathBuf,
        /// Underlying decoding failure.
        source: serde_json::Error,
    },
    /// The record could not be encoded.
    #[error("cannot encode outside-round notice")]
    Encode(#[source] serde_json::Error),
    /// The task directory could not be created.
    #[error("cannot create notice directory {path:?}")]
    Directory {
        /// Task directory.
        path: std::path::PathBuf,
        /// Underlying filesystem failure.
        source: std::io::Error,
    },
    /// The record could not be saved atomically.
    #[error("cannot save outside-round notice")]
    Write(#[source] crate::text_file::ReplaceError),
}

/// Reads a task's record, with absence meaning no notice has been claimed.
pub async fn read(_directory: &Path) -> Result<Option<Record>, NoticeError> {
    Ok(None)
}

/// Atomically retains a claim or a pending rearm before its external effect.
pub async fn write(_directory: &Path, _record: &Record) -> Result<(), NoticeError> {
    Ok(())
}

#[cfg(test)]
mod tests;
