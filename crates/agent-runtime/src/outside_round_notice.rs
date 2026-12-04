//! Durable suppression of notices until a committed run inside an open round.

use std::path::Path;

use agent_core::ids::RunId;
use serde::{Deserialize, Serialize};

/// Task-local filename, absent in installations that have never claimed a notice.
const FILE_NAME: &str = "outside-round-notice.json";
/// Maximum encoded record size in bytes; two run identifiers fit comfortably.
const MAX_BYTES: usize = 4096;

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
    /// The record could not be removed.
    #[error("cannot remove outside-round notice at {path:?}")]
    Remove {
        /// Record path.
        path: std::path::PathBuf,
        /// Underlying filesystem failure.
        source: std::io::Error,
    },
}

/// Reads a task's record, with absence meaning no notice has been claimed.
///
/// # Errors
/// Returns [`NoticeError::Read`] for unreadable or oversized records and
/// [`NoticeError::Parse`] for invalid records.
pub async fn read(directory: &Path) -> Result<Option<Record>, NoticeError> {
    let path = directory.join(FILE_NAME);
    let Some(file) = crate::text_file::read_text_file(&path, MAX_BYTES)
        .await
        .map_err(|source| NoticeError::Read {
            path: path.clone(),
            source,
        })?
    else {
        return Ok(None);
    };
    serde_json::from_str(&file.text)
        .map(Some)
        .map_err(|source| NoticeError::Parse { path, source })
}

/// Atomically retains a claim or a pending rearm before its external effect.
///
/// # Errors
/// Returns [`NoticeError::Directory`] when the task directory cannot be created,
/// [`NoticeError::Encode`] when serialization fails, and [`NoticeError::Write`]
/// when the atomic replacement fails.
pub async fn write(directory: &Path, record: &Record) -> Result<(), NoticeError> {
    tokio::fs::create_dir_all(directory)
        .await
        .map_err(|source| NoticeError::Directory {
            path: directory.to_owned(),
            source,
        })?;
    let text = serde_json::to_string(record).map_err(NoticeError::Encode)?;
    crate::text_file::replace_text_file(&directory.join(FILE_NAME), &text, 0o600)
        .await
        .map_err(NoticeError::Write)
}

/// Removes a task's notice record so that its claim is forgotten.
///
/// A missing record is not an error: the caller wants the record gone, and it is.
///
/// # Errors
/// Returns [`NoticeError::Read`] when the file cannot be removed.
pub async fn remove(directory: &Path) -> Result<(), NoticeError> {
    let path = directory.join(FILE_NAME);
    match tokio::fs::remove_file(&path).await {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(NoticeError::Read {
            path: path.clone(),
            source: crate::text_file::TextFileError::Read(source),
        }),
    }
}

#[cfg(test)]
mod tests;
