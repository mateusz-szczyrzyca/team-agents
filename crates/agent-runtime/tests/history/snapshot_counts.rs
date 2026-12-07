//! How many snapshots of a task the history has, and how many of them a prune removed: what `agent status <task>` shows.

use std::str::FromStr;

use agent_core::history::{Record, SnapshotRecord};
use agent_core::ids::{RoundId, TaskId};
use agent_core::snapshot_prune::{PruneReason, SnapshotCounts, SnapshotPrune};
use agent_core::state::CommitId;
use agent_runtime::history::{Reader, Store};
use rusqlite::Connection;

use super::support::{at, database};

/// The task the counts are of.
const TASK: &str = "task-20261120-100000-aaaa";
/// Another task, whose snapshots are not counted.
const OTHER_TASK: &str = "task-20261120-100000-bbbb";
/// A round of the task.
const ROUND: &str = "round-20261120-100000-r1r1";
/// A later round of the same task.
const LATER_ROUND: &str = "round-20261120-110000-r2r2";

fn task(text: &str) -> TaskId {
    TaskId::from_str(text).expect("a task ID")
}

fn snapshot(round: &str, task_text: &str, number: u32) -> Record {
    Record::Snapshot(Box::new(SnapshotRecord {
        round: RoundId::from_str(round).expect("a round ID"),
        task: task(task_text),
        number,
        at: at(1_700_000_000 + i64::from(number), 0),
        commit: CommitId::from_str(&"c".repeat(40)).expect("a commit ID"),
        head: CommitId::from_str(&"d".repeat(40)).expect("a commit ID"),
        bytes: 1024,
    }))
}

fn pruned(round: &str, numbers: &[u32]) -> SnapshotPrune {
    SnapshotPrune {
        round: RoundId::from_str(round).expect("a round ID"),
        task: task(TASK),
        at: at(1_700_000_100, 0),
        numbers: numbers.to_vec(),
        reason: PruneReason::BeyondKeep,
    }
}

#[test]
fn a_task_without_a_snapshot_has_none_kept_and_none_pruned() {
    let (_dir, path, db) = database();
    drop(db);

    let counts = Reader::open(&path)
        .expect("the history opens")
        .snapshot_counts_of_task(&task(TASK))
        .expect("the counts are read");

    assert_eq!(counts, SnapshotCounts { kept: 0, pruned: 0 });
}

#[test]
fn the_snapshots_of_a_task_in_every_round_are_counted_apart_from_the_pruned_and_from_other_tasks() {
    let (_dir, path, mut db) = database();
    db.write(&[
        snapshot(ROUND, TASK, 1),
        snapshot(ROUND, TASK, 2),
        snapshot(ROUND, TASK, 3),
        snapshot(LATER_ROUND, TASK, 1),
        snapshot(ROUND, OTHER_TASK, 1),
    ])
    .expect("the snapshots are written");
    db.write_snapshot_prunes(&[pruned(ROUND, &[1, 2])])
        .expect("the prune is written");
    drop(db);

    let counts = Reader::open(&path)
        .expect("the history opens")
        .snapshot_counts_of_task(&task(TASK))
        .expect("the counts are read");

    assert_eq!(counts, SnapshotCounts { kept: 2, pruned: 2 });
}

#[test]
fn a_history_of_schema_62_counts_every_snapshot_as_kept() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let connection = Connection::open(&path).expect("the database");
    connection
        .execute_batch(include_str!("../fixtures/history-before-snapshot-prunes-v62.sql"))
        .expect("the version 62 schema");
    connection
        .execute_batch(&format!(
            "INSERT INTO snapshots (round, task, n, at, commit_id, head, bytes) \
             VALUES ('{ROUND}', '{TASK}', 1, '2026-04-13T09:00:00Z', '{c}', '{d}', 1024);",
            c = "c".repeat(40),
            d = "d".repeat(40)
        ))
        .expect("a snapshot row");
    drop(connection);

    let counts = Reader::open(&path)
        .expect("the history opens")
        .snapshot_counts_of_task(&task(TASK))
        .expect("the counts are read");

    assert_eq!(counts, SnapshotCounts { kept: 1, pruned: 0 });
}
