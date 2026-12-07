//! The prunes of snapshots in the history: what was removed (round, task, numbers, why) is written, read back by round, a
//! history written before the table is migrated and reads as having none, and the snapshot rows stay.

use std::str::FromStr;

use agent_core::history::{Record, SnapshotRecord};
use agent_core::ids::{RoundId, TaskId};
use agent_core::snapshot_prune::{PruneReason, SnapshotPrune};
use agent_core::state::CommitId;
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader, Store};
use rusqlite::Connection;

use super::support::{at, database, roomy};

/// The round the prunes of these tests are of.
const ROUND: &str = "round-20261120-100000-r1r1";
/// Another round, to tell the prunes of a round apart.
const OTHER_ROUND: &str = "round-20261120-110000-r2r2";
/// A task whose name sorts first.
const FIRST_TASK: &str = "task-20261120-100000-aaaa";
/// A task whose name sorts after [`FIRST_TASK`].
const SECOND_TASK: &str = "task-20261120-100000-bbbb";

fn round(text: &str) -> RoundId {
    RoundId::from_str(text).expect("a round ID")
}

fn prune(round_text: &str, task: &str, numbers: &[u32], reason: PruneReason, second: i64) -> SnapshotPrune {
    SnapshotPrune {
        round: round(round_text),
        task: TaskId::from_str(task).expect("a task ID"),
        at: at(1_700_000_000 + second, 0),
        numbers: numbers.to_vec(),
        reason,
    }
}

fn snapshot(task: &str, number: u32) -> Record {
    snapshot_in(ROUND, task, number)
}

fn snapshot_in(round_text: &str, task: &str, number: u32) -> Record {
    Record::Snapshot(Box::new(SnapshotRecord {
        round: round(round_text),
        task: TaskId::from_str(task).expect("a task ID"),
        number,
        at: at(1_700_000_000 + i64::from(number), 0),
        commit: CommitId::from_str(&"c".repeat(40)).expect("a commit ID"),
        head: CommitId::from_str(&"d".repeat(40)).expect("a commit ID"),
        bytes: 1024,
    }))
}

/// Writes the snapshot rows the `prunes` are of: a prune marks snapshots the history has.
fn seed(db: &mut HistoryDb, prunes: &[SnapshotPrune]) {
    let rows: Vec<Record> = prunes
        .iter()
        .flat_map(|prune| {
            prune
                .numbers
                .iter()
                .map(|number| snapshot_in(prune.round.as_str(), prune.task.as_str(), *number))
        })
        .collect();
    db.write(&rows).expect("the snapshots are written");
}

#[test]
fn prunes_are_read_back_by_round_oldest_first_with_their_numbers_and_reason() {
    let (_dir, path, mut db) = database();
    let written = [
        prune(ROUND, SECOND_TASK, &[1], PruneReason::BeyondKeep, 30),
        prune(OTHER_ROUND, FIRST_TASK, &[4, 5], PruneReason::RoundMerged, 20),
        prune(ROUND, FIRST_TASK, &[1, 2, 7], PruneReason::RoundMerged, 10),
    ];
    seed(&mut db, &written);
    db.write_snapshot_prunes(&written).expect("the prunes are written");
    drop(db);

    let read = Reader::open(&path)
        .expect("the history opens")
        .snapshot_prunes_of_round(&round(ROUND))
        .expect("the prunes are read");

    assert_eq!(read, vec![written[2].clone(), written[0].clone()]);
}

#[test]
fn every_reason_is_kept_as_it_was_written() {
    let (_dir, path, mut db) = database();
    let written = [
        prune(ROUND, FIRST_TASK, &[1], PruneReason::BeyondKeep, 1),
        prune(ROUND, FIRST_TASK, &[2], PruneReason::RoundMerged, 2),
        prune(ROUND, FIRST_TASK, &[3], PruneReason::MergedEarlier, 3),
    ];
    seed(&mut db, &written);
    db.write_snapshot_prunes(&written).expect("the prunes are written");
    drop(db);

    let read = Reader::open(&path)
        .expect("the history opens")
        .snapshot_prunes_of_round(&round(ROUND))
        .expect("the prunes are read");

    assert_eq!(read, written.to_vec());
}

#[test]
fn a_round_that_was_never_pruned_has_no_prune() {
    let (_dir, path, db) = database();
    drop(db);

    let read = Reader::open(&path)
        .expect("the history opens")
        .snapshot_prunes_of_round(&round(ROUND))
        .expect("the prunes are read");

    assert_eq!(read, Vec::new());
}

/// A history in the shape of schema 62, the last before the prunes of snapshots, with one snapshot.
fn version_62() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    Connection::open(&path)
        .expect("the database")
        .execute_batch(include_str!("../fixtures/history-before-snapshot-prunes-v62.sql"))
        .expect("the version 62 schema");
    Connection::open(&path)
        .expect("the database")
        .execute_batch(&format!(
            "INSERT INTO snapshots (round, task, n, at, commit_id, head, bytes) \
             VALUES ('{ROUND}', '{FIRST_TASK}', 1, '2026-04-13T09:00:00Z', '{c}', '{d}', 1024);",
            c = "c".repeat(40),
            d = "d".repeat(40)
        ))
        .expect("a snapshot row");
    (dir, path)
}

#[test]
fn a_history_of_schema_62_reads_as_having_no_prune_before_it_is_migrated() {
    let (_dir, path) = version_62();

    let read = Reader::open(&path)
        .expect("the history opens")
        .snapshot_prunes_of_round(&round(ROUND))
        .expect("the prunes are read");

    assert_eq!(read, Vec::new());
}

#[test]
fn a_history_of_schema_62_is_migrated_keeps_its_snapshots_and_takes_a_prune() {
    let (_dir, path) = version_62();
    let told = Reader::open(&path)
        .expect("the history opens")
        .snapshots_of_round(&round(ROUND))
        .expect("the snapshots are read");

    let mut db = HistoryDb::open(&path, roomy()).expect("the old history opens and migrates");
    db.write(&[snapshot(FIRST_TASK, 2)])
        .expect("a snapshot after the migration");
    let written = prune(ROUND, FIRST_TASK, &[1], PruneReason::MergedEarlier, 9);
    db.write_snapshot_prunes(std::slice::from_ref(&written))
        .expect("the prune is written");
    drop(db);

    let migrated = MIGRATIONS
        .iter()
        .find(|migration| migration.sql == include_str!("../../src/history/063-snapshot-prunes.sql"))
        .expect("the migration of the prunes")
        .version;
    let raw = Connection::open(&path).expect("the database");
    let version: u32 = raw
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("the version");
    assert!(version >= migrated);
    let reader = Reader::open(&path).expect("the history opens");
    let snapshots = reader
        .snapshots_of_round(&round(ROUND))
        .expect("the snapshots are read");
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[0], told[0]);
    assert_eq!(
        reader
            .snapshot_prunes_of_round(&round(ROUND))
            .expect("the prunes are read"),
        vec![written]
    );
}

#[test]
fn a_prune_of_a_snapshot_the_history_has_no_row_of_marks_the_rows_it_has() {
    let (_dir, path, mut db) = database();
    db.write(&[snapshot(FIRST_TASK, 1)]).expect("a snapshot");
    let partly_known = [prune(ROUND, FIRST_TASK, &[1, 2], PruneReason::BeyondKeep, 1)];

    db.write_snapshot_prunes(&partly_known)
        .expect("the prune is written: a reference without a row has nothing to mark");

    drop(db);
    let read = Reader::open(&path)
        .expect("the history opens")
        .snapshot_prunes_of_round(&round(ROUND))
        .expect("the prunes are read");
    assert_eq!(read, vec![prune(ROUND, FIRST_TASK, &[1], PruneReason::BeyondKeep, 1)]);
}

#[test]
fn a_snapshot_pruned_twice_keeps_its_first_mark() {
    let (_dir, path, mut db) = database();
    let first = prune(ROUND, FIRST_TASK, &[1], PruneReason::BeyondKeep, 1);
    seed(&mut db, std::slice::from_ref(&first));
    db.write_snapshot_prunes(std::slice::from_ref(&first))
        .expect("the first prune");
    let again = prune(ROUND, FIRST_TASK, &[1], PruneReason::RoundMerged, 2);

    db.write_snapshot_prunes(&[again]).expect("the second prune");

    drop(db);
    let read = Reader::open(&path)
        .expect("the history opens")
        .snapshot_prunes_of_round(&round(ROUND))
        .expect("the prunes are read");
    assert_eq!(read, vec![first]);
}

#[test]
fn a_prune_naming_no_number_is_refused_and_marks_nothing() {
    let (_dir, path, mut db) = database();
    db.write(&[snapshot(FIRST_TASK, 1)]).expect("a snapshot");
    let empty = [prune(ROUND, FIRST_TASK, &[], PruneReason::BeyondKeep, 1)];

    let result = db.write_snapshot_prunes(&empty);

    assert!(
        matches!(result, Err(agent_runtime::history::WriteError::Rule { .. })),
        "{result:?}"
    );
    drop(db);
    let read = Reader::open(&path)
        .expect("the history opens")
        .snapshot_prunes_of_round(&round(ROUND))
        .expect("the prunes are read");
    assert_eq!(read, Vec::new());
}
