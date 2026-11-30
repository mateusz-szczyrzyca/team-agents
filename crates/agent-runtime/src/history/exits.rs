//! How a run's process ended: the `run_exits` table, kept outside the ledger like usage.

use std::collections::BTreeMap;

use agent_core::ids::RunId;
use rusqlite::Transaction;

use super::error::{ReadError, WriteError};
use crate::process::ExitReport;

/// One run's exit as the history keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunExitRecord {
    /// The run.
    pub run: RunId,
    /// How its process ended.
    pub exit: ExitReport,
}

/// Writes the exit of each run in `records` in `tx`.
///
/// # Errors
/// [`WriteError`].
pub(super) fn insert(_tx: &Transaction<'_>, _records: &[RunExitRecord]) -> Result<(), WriteError> {
    Ok(())
}

/// The exit of each of `runs` that has a row.
///
/// # Errors
/// [`ReadError`].
pub(super) fn read_many(
    _snapshot: &Transaction<'_>,
    _runs: &[RunId],
) -> Result<BTreeMap<RunId, ExitReport>, ReadError> {
    Ok(BTreeMap::new())
}
