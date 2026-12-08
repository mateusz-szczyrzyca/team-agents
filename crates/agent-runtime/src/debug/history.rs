//! History collection for debug diagnostics, reading live databases without modifying home files.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::history::ReadError;
use agent_core::cli::RunUsage;
use agent_core::history::{Record, SequencedRecord, Step};
use agent_core::ids::{RunId, TaskId, TeamId};

#[cfg(test)]
mod tests;

/// Per-file disk-copy ceiling (64 GiB), allowing long-lived homes without unbounded copies.
pub(crate) const MAX_HISTORY_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Maximum snapshot attempts when the daemon changes a source during copying.
const SNAPSHOT_ATTEMPTS: u8 = 3;

/// Why reading live history failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum HistoryCollectionError {
    /// A database or sidecar file exceeds the maximum permitted size.
    #[error("history file {} exceeds limit ({size} bytes > {limit} bytes)", path.display())]
    TooLarge {
        /// File that exceeded the limit.
        path: PathBuf,
        /// Observed size in bytes.
        size: u64,
        /// Maximum allowed size in bytes.
        limit: u64,
    },
    /// The database or WAL file could not be read or copied.
    #[error("cannot read database file {}", path.display())]
    Io {
        /// Path that could not be accessed.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The database file changed during snapshot creation.
    #[error("history changed during collection")]
    Changed,
    /// Reading history records failed.
    #[error("cannot read history records")]
    Read(#[source] ReadError),
}

/// Extracts the [`RunId`] associated with a [`Record`], if any.
#[must_use]
pub(crate) fn record_run_id(record: &Record) -> Option<&RunId> {
    match record {
        Record::Run(r) => Some(&r.run),
        Record::Launch(l) => Some(&l.run),
        Record::Step(s) => Some(&s.run),
        Record::RunStopCause { run, .. } => Some(run),
        Record::RunEnd(e) => Some(&e.run),
        Record::Changes(c) => Some(&c.run),
        Record::Session(s) => Some(&s.run),
        Record::Team(_) | Record::Round(_) | Record::Event(_) | Record::Snapshot(_) => None,
    }
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut path = db_path.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

/// Fingerprint of a history file on disk before or after copying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    /// File size in bytes.
    len: u64,
    /// Last modification timestamp.
    modified: std::time::SystemTime,
}

/// Fingerprints of database and sidecar files across the copy operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HistoryStamp {
    /// Main database file stamp.
    db: FileStamp,
    /// WAL sidecar file stamp, if present.
    wal: Option<FileStamp>,
    /// SHM sidecar file stamp, if present.
    shm: Option<FileStamp>,
}

fn file_stamp(path: &Path) -> Result<Option<FileStamp>, HistoryCollectionError> {
    match std::fs::metadata(path) {
        Ok(metadata) => {
            let modified = metadata.modified().map_err(|err| HistoryCollectionError::Io {
                path: path.to_path_buf(),
                source: err,
            })?;
            Ok(Some(FileStamp {
                len: metadata.len(),
                modified,
            }))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(HistoryCollectionError::Io {
            path: path.to_path_buf(),
            source: err,
        }),
    }
}

fn take_history_stamp(
    db_path: &Path,
    wal_path: &Path,
    shm_path: &Path,
    limit: u64,
) -> Result<HistoryStamp, HistoryCollectionError> {
    let db = file_stamp(db_path)?.ok_or_else(|| HistoryCollectionError::Io {
        path: db_path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::NotFound, "history database does not exist"),
    })?;
    if db.len > limit {
        return Err(HistoryCollectionError::TooLarge {
            path: db_path.to_path_buf(),
            size: db.len,
            limit,
        });
    }

    let wal = file_stamp(wal_path)?;
    if let Some(w) = wal
        && w.len > limit
    {
        return Err(HistoryCollectionError::TooLarge {
            path: wal_path.to_path_buf(),
            size: w.len,
            limit,
        });
    }

    let shm = file_stamp(shm_path)?;
    if let Some(s) = shm
        && s.len > limit
    {
        return Err(HistoryCollectionError::TooLarge {
            path: shm_path.to_path_buf(),
            size: s.len,
            limit,
        });
    }

    Ok(HistoryStamp { db, wal, shm })
}

fn copy_bounded(source: &Path, destination: &Path, limit: u64) -> Result<u64, HistoryCollectionError> {
    let metadata = std::fs::metadata(source).map_err(|err| HistoryCollectionError::Io {
        path: source.to_path_buf(),
        source: err,
    })?;
    if metadata.len() > limit {
        return Err(HistoryCollectionError::TooLarge {
            path: source.to_path_buf(),
            size: metadata.len(),
            limit,
        });
    }

    let mut reader = std::fs::File::open(source).map_err(|err| HistoryCollectionError::Io {
        path: source.to_path_buf(),
        source: err,
    })?;
    let mut writer = std::fs::File::create(destination).map_err(|err| HistoryCollectionError::Io {
        path: destination.to_path_buf(),
        source: err,
    })?;

    let mut take = std::io::Read::take(&mut reader, limit.saturating_add(1));
    let copied = std::io::copy(&mut take, &mut writer).map_err(|err| HistoryCollectionError::Io {
        path: source.to_path_buf(),
        source: err,
    })?;
    if copied > limit {
        return Err(HistoryCollectionError::TooLarge {
            path: source.to_path_buf(),
            size: copied,
            limit,
        });
    }

    writer.flush().map_err(|err| HistoryCollectionError::Io {
        path: destination.to_path_buf(),
        source: err,
    })?;
    Ok(copied)
}

/// Reads the history records for `team` from `history_path` without modifying any files in its directory.
///
/// # Errors
/// [`HistoryCollectionError::TooLarge`] if database or sidecar files exceed [`MAX_HISTORY_BYTES`].
/// [`HistoryCollectionError::Io`] if files could not be read or copied.
/// [`HistoryCollectionError::Changed`] if the source changes during all three copy attempts.
/// [`HistoryCollectionError::Read`] if reading records from the snapshot fails.
pub(crate) fn read_live_team_history(
    history_path: &Path,
    team: &TeamId,
) -> Result<Vec<SequencedRecord>, HistoryCollectionError> {
    read_with_copy(history_path, team, &mut copy_bounded)
}

fn read_with_copy(
    history_path: &Path,
    team: &TeamId,
    copy: &mut impl FnMut(&Path, &Path, u64) -> Result<u64, HistoryCollectionError>,
) -> Result<Vec<SequencedRecord>, HistoryCollectionError> {
    if file_stamp(history_path)?.is_none() {
        return Ok(Vec::new());
    }
    for _attempt in 0..SNAPSHOT_ATTEMPTS {
        match snapshot(history_path, team, copy) {
            Err(HistoryCollectionError::Changed) => {}
            result => return result,
        }
    }
    Err(HistoryCollectionError::Changed)
}

/// The team of the latest run of `task` in the live history at `history_path`, read from a copy of the database like the
/// records of a team; `None` when the history has no run of the task.
///
/// # Errors
/// [`HistoryCollectionError`] as [`read_live_run_usage`] makes it.
pub(crate) fn read_live_task_team(
    history_path: &Path,
    task: &TaskId,
) -> Result<Option<TeamId>, HistoryCollectionError> {
    if file_stamp(history_path)?.is_none() {
        return Ok(None);
    }
    for _attempt in 0..SNAPSHOT_ATTEMPTS {
        match snapshot_with(history_path, &mut copy_bounded, |copied| team_of_task(copied, task)) {
            Err(HistoryCollectionError::Changed) => {}
            result => return result,
        }
    }
    Err(HistoryCollectionError::Changed)
}

/// The team of the newest run of `task` in the database at `copied`.
fn team_of_task(copied: &Path, task: &TaskId) -> Result<Option<TeamId>, HistoryCollectionError> {
    let reader = crate::history::Reader::open(copied).map_err(HistoryCollectionError::Read)?;
    let newest = reader
        .newest_runs_of_task(task, std::num::NonZeroUsize::MIN)
        .map_err(HistoryCollectionError::Read)?;
    Ok(newest.runs.last().map(|row| row.start.value.team.clone()))
}

/// The usage of the runs in `runs` as the live history at `history_path` says it: read from a copy of the database like
/// the records of a team, so the home is not written to. A run without a row is not in the result.
pub(crate) fn read_live_run_usage(
    history_path: &Path,
    runs: &[RunId],
) -> Result<Vec<(RunId, RunUsage)>, HistoryCollectionError> {
    if file_stamp(history_path)?.is_none() {
        return Ok(Vec::new());
    }
    for _attempt in 0..SNAPSHOT_ATTEMPTS {
        match snapshot_with(history_path, &mut copy_bounded, |copied| usage_of(copied, runs)) {
            Err(HistoryCollectionError::Changed) => {}
            result => return result,
        }
    }
    Err(HistoryCollectionError::Changed)
}

/// The steps of the runs in `runs` as the live history at `history_path` says them, for each run in the order it
/// recorded them: read from a copy of the database like the records of a team, so the home is not written to. A run
/// without a step is not in the result.
///
/// # Errors
/// [`HistoryCollectionError`] as [`read_live_run_usage`] makes it.
pub(crate) fn read_live_run_steps(
    history_path: &Path,
    runs: &[RunId],
) -> Result<Vec<(RunId, Vec<Step>)>, HistoryCollectionError> {
    if file_stamp(history_path)?.is_none() {
        return Ok(Vec::new());
    }
    for _attempt in 0..SNAPSHOT_ATTEMPTS {
        match snapshot_with(history_path, &mut copy_bounded, |copied| steps_of(copied, runs)) {
            Err(HistoryCollectionError::Changed) => {}
            result => return result,
        }
    }
    Err(HistoryCollectionError::Changed)
}

/// The steps of `runs`, the runs that have one, in the order of `runs`; a run without a step is left out.
fn steps_of(copied: &Path, runs: &[RunId]) -> Result<Vec<(RunId, Vec<Step>)>, HistoryCollectionError> {
    let reader = crate::history::Reader::open(copied).map_err(HistoryCollectionError::Read)?;
    let mut found = Vec::new();
    for run in runs {
        let steps = reader.steps(run).map_err(HistoryCollectionError::Read)?;
        if !steps.is_empty() {
            found.push((run.clone(), steps.into_iter().map(|stored| stored.value).collect()));
        }
    }
    Ok(found)
}

/// The usage rows of `runs` in the database at `copied`.
fn usage_of(copied: &Path, runs: &[RunId]) -> Result<Vec<(RunId, RunUsage)>, HistoryCollectionError> {
    let reader = crate::history::Reader::open(copied).map_err(HistoryCollectionError::Read)?;
    let found = reader.run_usages(runs).map_err(HistoryCollectionError::Read)?;
    Ok(found.into_iter().collect())
}

fn snapshot(
    history_path: &Path,
    team: &TeamId,
    copy: &mut impl FnMut(&Path, &Path, u64) -> Result<u64, HistoryCollectionError>,
) -> Result<Vec<SequencedRecord>, HistoryCollectionError> {
    snapshot_with(history_path, copy, |copied| {
        let reader = crate::history::Reader::open(copied).map_err(HistoryCollectionError::Read)?;
        reader.team_records(team).map_err(HistoryCollectionError::Read)
    })
}

/// Copies the database at `history_path` with its sidecars, checks that nothing changed while copying, and reads the
/// copy with `read`.
fn snapshot_with<T>(
    history_path: &Path,
    copy: &mut impl FnMut(&Path, &Path, u64) -> Result<u64, HistoryCollectionError>,
    read: impl FnOnce(&Path) -> Result<T, HistoryCollectionError>,
) -> Result<T, HistoryCollectionError> {
    let wal_path = sidecar_path(history_path, "-wal");
    let shm_path = sidecar_path(history_path, "-shm");

    let before = take_history_stamp(history_path, &wal_path, &shm_path, MAX_HISTORY_BYTES)?;

    let temp_dir = tempfile::Builder::new()
        .prefix("debug-history-")
        .tempdir()
        .map_err(|source| HistoryCollectionError::Io {
            path: history_path.to_path_buf(),
            source,
        })?;

    let copied_db = temp_dir.path().join("history.db");
    let copied_wal = temp_dir.path().join("history.db-wal");
    let copied_shm = temp_dir.path().join("history.db-shm");

    copy(history_path, &copied_db, MAX_HISTORY_BYTES)?;

    if let Some(w) = before.wal
        && w.len > 0
    {
        copy(&wal_path, &copied_wal, MAX_HISTORY_BYTES)?;
    }

    if let Some(s) = before.shm
        && s.len > 0
    {
        copy(&shm_path, &copied_shm, MAX_HISTORY_BYTES)?;
    }

    let after = take_history_stamp(history_path, &wal_path, &shm_path, MAX_HISTORY_BYTES)?;
    if before != after {
        return Err(HistoryCollectionError::Changed);
    }

    read(&copied_db)
}
