//! The prunes of snapshots: which snapshots of a task in a round the daemon removed, when and why. A prune is kept as a mark
//! on the rows of the `snapshots` table; a row that is marked is a snapshot whose reference is gone.

use std::str::FromStr;

use agent_core::ids::{RoundId, TaskId};
use agent_core::snapshot_prune::{PruneReason, SnapshotCounts, SnapshotPrune};
use rusqlite::{Transaction, params};

use super::codec::{parse_time, time_text};
use super::error::{ReadError, RecordKind, WriteError};
use super::reader::Row_;

/// The error of an SQL statement of the prunes.
fn sql(source: rusqlite::Error) -> WriteError {
    WriteError::Sqlite {
        record: RecordKind::Snapshot,
        source,
    }
}

/// Marks in `tx` the snapshots `prunes` name as removed. A snapshot that is marked already keeps its first mark.
///
/// # Errors
/// [`WriteError`]: a prune with no number, or a refusal of the database.
pub(super) fn insert(tx: &Transaction<'_>, prunes: &[SnapshotPrune]) -> Result<(), WriteError> {
    for prune in prunes {
        if prune.numbers.is_empty() {
            return Err(WriteError::Rule {
                record: RecordKind::Snapshot,
                rule: "a prune of snapshots names at least one number",
            });
        }
        let reason: &'static str = prune.reason.into();
        for number in &prune.numbers {
            let known: i64 = tx
                .query_row(
                    "SELECT count(*) FROM snapshots WHERE round = ?1 AND task = ?2 AND n = ?3",
                    params![prune.round.as_str(), prune.task.as_str(), i64::from(*number)],
                    |row| row.get(0),
                )
                .map_err(sql)?;
            // A reference the history has no row of (a worker's recovery writes its snapshots without a record) has no
            // row to mark: the reference is gone all the same, and the other numbers of the prune are still marked.
            if known == 0 {
                continue;
            }
            tx.execute(
                "UPDATE snapshots SET pruned_at = ?4, prune_reason = ?5 \
                 WHERE round = ?1 AND task = ?2 AND n = ?3 AND pruned_at IS NULL",
                params![
                    prune.round.as_str(),
                    prune.task.as_str(),
                    i64::from(*number),
                    time_text(prune.at),
                    reason
                ],
            )
            .map_err(sql)?;
        }
    }
    Ok(())
}

/// The prunes of `round`, oldest first: the snapshots marked at the same time, for the same reason, of one task are one prune.
///
/// # Errors
/// [`ReadError`] when a row or the database cannot be read.
pub(super) fn read(snapshot: &Transaction<'_>, round: &RoundId) -> Result<Vec<SnapshotPrune>, ReadError> {
    let table = "snapshots";
    let query = |source| ReadError::Query { table, source };
    let mut statement = snapshot
        .prepare(
            "SELECT task, n, pruned_at, prune_reason FROM snapshots \
             WHERE round = ?1 AND pruned_at IS NOT NULL ORDER BY pruned_at, task, prune_reason, n",
        )
        .map_err(query)?;
    let mut rows = statement.query(params![round.as_str()]).map_err(query)?;
    let mut prunes: Vec<SnapshotPrune> = Vec::new();
    while let Some(row) = rows.next().map_err(query)? {
        let task: String = row.get(0).map_err(query)?;
        let n: i64 = row.get(1).map_err(query)?;
        let at: String = row.get(2).map_err(query)?;
        let reason: Option<String> = row.get(3).map_err(query)?;
        let here = Row_::of(table, format!("{round}/{task}/{n}"));
        let Some(reason) = reason else {
            return Err(here.rule("prune_reason", "a pruned snapshot has its reason"));
        };
        let Ok(reason) = PruneReason::from_str(&reason) else {
            return Err(here.rule(
                "prune_reason",
                "a prune's reason is beyond_keep, round_merged or merged_earlier",
            ));
        };
        let number = here.value("n", u32::try_from(n))?;
        let task = here.value("task", TaskId::from_str(&task))?;
        let at = here.value("pruned_at", parse_time(&at))?;
        match prunes.last_mut() {
            Some(last) if last.task == task && last.at == at && last.reason == reason => last.numbers.push(number),
            _ => prunes.push(SnapshotPrune {
                round: round.clone(),
                task,
                at,
                numbers: vec![number],
                reason,
            }),
        }
    }
    Ok(prunes)
}

/// The counts of the snapshots of `task` in every round. A history written before the prunes has no column that marks a
/// pruned snapshot: all of them are kept (`marked` is false).
///
/// # Errors
/// [`ReadError`] when a row or the database cannot be read, or a count does not fit.
pub(super) fn counts_of_task(
    snapshot: &Transaction<'_>,
    task: &TaskId,
    marked: bool,
) -> Result<SnapshotCounts, ReadError> {
    let table = "snapshots";
    let query = |source| ReadError::Query { table, source };
    let sql = if marked {
        "SELECT count(*), coalesce(sum(pruned_at IS NOT NULL), 0) FROM snapshots WHERE task = ?1"
    } else {
        "SELECT count(*), 0 FROM snapshots WHERE task = ?1"
    };
    let (all, pruned): (i64, i64) = snapshot
        .query_row(sql, params![task.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(query)?;
    let here = Row_::of(table, task.to_string());
    let all = here.value("count", u32::try_from(all))?;
    let pruned = here.value("pruned", u32::try_from(pruned))?;
    Ok(SnapshotCounts {
        kept: all.saturating_sub(pruned),
        pruned,
    })
}
