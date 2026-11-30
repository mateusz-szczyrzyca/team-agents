//! How a run's process ended: the `run_exits` table, kept outside the ledger like usage.

use std::collections::{BTreeMap, HashMap};

use agent_core::ids::RunId;
use rusqlite::{Transaction, params, params_from_iter};

use super::error::{ReadError, RecordKind, ValueProblem, WriteError};
use crate::process::ExitReport;

/// One run's exit as the history keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunExitRecord {
    /// The run.
    pub run: RunId,
    /// How its process ended.
    pub exit: ExitReport,
}

/// The record an exit write is reported as in an error: the exit has no kind of its own in the ledger, and it is kept
/// beside the run.
const RECORD: RecordKind = RecordKind::Run;

/// The table the exits are kept in.
const TABLE: &str = "run_exits";

/// Writes the exit of each run in `records` in `tx`. A run that has its exit already keeps the first one.
///
/// # Errors
/// [`WriteError`]: a refusal of the database (a run that the history does not have is refused by its foreign key).
pub(super) fn insert(tx: &Transaction<'_>, records: &[RunExitRecord]) -> Result<(), WriteError> {
    for record in records {
        let (code, signal) = match record.exit {
            ExitReport::Exited { code } => (Some(i64::from(code)), None),
            ExitReport::Signaled { signal } => (None, Some(i64::from(signal))),
        };
        tx.execute(
            "INSERT INTO run_exits (run, code, signal) VALUES (?1, ?2, ?3) ON CONFLICT (run) DO NOTHING",
            params![record.run.as_str(), code, signal],
        )
        .map_err(|source| WriteError::Sqlite { record: RECORD, source })?;
    }
    Ok(())
}

/// Whether the history has the table of exits: one written before migration 42 has none, and none of its runs has an
/// exit, so none is told.
///
/// # Errors
/// [`ReadError::Query`] when the schema cannot be read.
fn has_table(snapshot: &Transaction<'_>) -> Result<bool, ReadError> {
    let tables: i64 = snapshot
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![TABLE],
            |row| row.get(0),
        )
        .map_err(|source| ReadError::Query { table: TABLE, source })?;
    Ok(tables != 0)
}

/// An exit read from the columns of its row: exactly one of the code and the signal is there, and it fits what a
/// process reports.
///
/// # Errors
/// [`ReadError::Value`] for a row with both columns or neither, or a number that is no code or no signal.
fn exit_of(run: &RunId, code: Option<i64>, signal: Option<i64>) -> Result<ExitReport, ReadError> {
    let refused = |column, source| ReadError::Value {
        table: TABLE,
        column,
        key: run.to_string(),
        source,
    };
    match (code, signal) {
        (Some(code), None) => i32::try_from(code)
            .map(|code| ExitReport::Exited { code })
            .map_err(|source| refused("code", ValueProblem::Number(source))),
        (None, Some(signal)) => i32::try_from(signal)
            .map(|signal| ExitReport::Signaled { signal })
            .map_err(|source| refused("signal", ValueProblem::Number(source))),
        (Some(_), Some(_)) | (None, None) => Err(refused(
            "code",
            ValueProblem::Rule {
                rule: "a run ended by a code or by a signal, and by one of them",
            },
        )),
    }
}

/// How many runs one query of [`read_many`] asks for: far below the number of variables SQLite accepts in a statement,
/// whatever its build.
const RUNS_PER_QUERY: usize = 500;

/// The exit of each of `runs` that has a row, read in the one snapshot of `snapshot` with one query for each
/// [`RUNS_PER_QUERY`] runs; a run without a row is not in the result, and a history without the table has none.
///
/// # Errors
/// [`ReadError::Query`] when a row cannot be read, [`ReadError::Value`] when a row is neither a code nor a signal.
pub(super) fn read_many(snapshot: &Transaction<'_>, runs: &[RunId]) -> Result<BTreeMap<RunId, ExitReport>, ReadError> {
    let mut found = BTreeMap::new();
    if runs.is_empty() || !has_table(snapshot)? {
        return Ok(found);
    }
    let query_error = |source| ReadError::Query { table: TABLE, source };
    for chunk in runs.chunks(RUNS_PER_QUERY) {
        let asked: HashMap<&str, &RunId> = chunk.iter().map(|run| (run.as_str(), run)).collect();
        let marks = vec!["?"; chunk.len()].join(", ");
        let mut statement = snapshot
            .prepare(&format!(
                "SELECT run, code, signal FROM run_exits WHERE run IN ({marks})"
            ))
            .map_err(query_error)?;
        let rows = statement
            .query_map(params_from_iter(chunk.iter().map(RunId::as_str)), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            })
            .map_err(query_error)?;
        for row in rows {
            let (id, code, signal) = row.map_err(query_error)?;
            // The query asked for these runs only: an id that is none of them cannot come back.
            let Some(run) = asked.get(id.as_str()) else {
                continue;
            };
            found.insert((*run).clone(), exit_of(run, code, signal)?);
        }
    }
    Ok(found)
}
