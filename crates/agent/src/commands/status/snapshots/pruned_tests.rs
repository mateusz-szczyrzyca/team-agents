//! What `agent status` says of the snapshots a prune removed: the round's line marks a pruned last snapshot, and the task's
//! line counts the kept and the pruned.

use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::history::{MaxTextBytes, Record, SnapshotRecord};
use agent_core::ids::{RoundId, TaskId};
use agent_core::local_time::Zone;
use agent_core::snapshot_prune::{PruneReason, SnapshotPrune};
use agent_core::state::{CommitId, Timestamp};
use agent_runtime::history::{HistoryDb, Store};
use agent_runtime::store::Home;
use time::UtcOffset;

use super::{snapshot_count_line, snapshot_lines_with_prunes, snapshots_of};

/// The round of the snapshots of these tests.
const ROUND: &str = "round-20261120-100000-r1r1";
/// The task of the snapshots of these tests.
const TASK: &str = "task-20261120-100000-aaaa";

fn at(seconds: i64) -> Timestamp {
    Timestamp::from_utc(time::UtcDateTime::from_unix_timestamp(seconds).unwrap()).unwrap()
}

fn snapshot(number: u32, seconds: i64, bytes: u64) -> SnapshotRecord {
    SnapshotRecord {
        round: RoundId::from_str(ROUND).unwrap(),
        task: TaskId::from_str(TASK).unwrap(),
        number,
        at: at(seconds),
        commit: CommitId::from_str(&"c".repeat(40)).unwrap(),
        head: CommitId::from_str(&"d".repeat(40)).unwrap(),
        bytes,
    }
}

fn prune(numbers: &[u32], reason: PruneReason) -> SnapshotPrune {
    SnapshotPrune {
        round: RoundId::from_str(ROUND).unwrap(),
        task: TaskId::from_str(TASK).unwrap(),
        at: at(7_200),
        numbers: numbers.to_vec(),
        reason,
    }
}

/// A home with a history that holds snapshots 1 to 3 of the task, and the prune of 1 and 2 beyond the bound.
fn home_with_pruned_snapshots() -> (tempfile::TempDir, Home) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = Home::new(&AbsolutePath::from_str(root.to_str().unwrap()).unwrap());
    let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    db.write(&[
        Record::Snapshot(Box::new(snapshot(1, 3_605, 10))),
        Record::Snapshot(Box::new(snapshot(2, 3_665, 20))),
        Record::Snapshot(Box::new(snapshot(3, 3_725, 30))),
    ])
    .unwrap();
    db.write_snapshot_prunes(&[prune(&[1, 2], PruneReason::BeyondKeep)])
        .unwrap();
    drop(db);
    (dir, home)
}

#[test]
fn a_pruned_older_snapshot_leaves_the_line_of_the_last_one_as_it_was() {
    let snapshots = [snapshot(1, 3_605, 10), snapshot(2, 3_665, 20)];

    assert_eq!(
        snapshot_lines_with_prunes(
            &snapshots,
            &[prune(&[1], PruneReason::BeyondKeep)],
            Zone::Fixed(UtcOffset::UTC)
        ),
        "  snapshot task-20261120-100000-aaaa number 2 at 1970-01-01 01:01:05, 20 bytes\n"
    );
}

#[test]
fn a_pruned_last_snapshot_is_shown_as_pruned_with_the_reason() {
    let snapshots = [snapshot(1, 3_605, 10), snapshot(2, 3_665, 20)];

    assert_eq!(
        snapshot_lines_with_prunes(
            &snapshots,
            &[prune(&[1, 2], PruneReason::RoundMerged)],
            Zone::Fixed(UtcOffset::UTC)
        ),
        "  snapshot task-20261120-100000-aaaa number 2 at 1970-01-01 01:01:05, 20 bytes, pruned (round_merged)\n"
    );
}

#[test]
fn the_status_of_a_round_reads_the_prunes_from_the_history() {
    let (_dir, home) = home_with_pruned_snapshots();
    let round = RoundId::from_str(ROUND).unwrap();

    assert_eq!(
        snapshots_of(&home, &round, Zone::Fixed(UtcOffset::UTC)),
        "  snapshot task-20261120-100000-aaaa number 3 at 1970-01-01 01:02:05, 30 bytes\n"
    );
}

#[test]
fn the_status_of_a_task_counts_what_is_kept_and_what_was_pruned() {
    let (_dir, home) = home_with_pruned_snapshots();

    assert_eq!(
        snapshot_count_line(&home, &TaskId::from_str(TASK).unwrap()),
        "snapshots: 1 kept, 2 pruned\n"
    );
}

#[test]
fn a_task_without_snapshots_has_no_line() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = Home::new(&AbsolutePath::from_str(root.to_str().unwrap()).unwrap());
    drop(HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap());

    assert_eq!(snapshot_count_line(&home, &TaskId::from_str(TASK).unwrap()), "");
}

#[test]
fn a_history_that_cannot_be_read_is_said_in_the_line() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = Home::new(&AbsolutePath::from_str(root.to_str().unwrap()).unwrap());

    let line = snapshot_count_line(&home, &TaskId::from_str(TASK).unwrap());

    assert!(line.starts_with("snapshots: cannot be read ("), "{line:?}");
}

#[test]
fn a_last_snapshot_the_history_marks_as_pruned_is_shown_so_by_the_round_status() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = Home::new(&AbsolutePath::from_str(root.to_str().unwrap()).unwrap());
    let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    db.write(&[
        Record::Snapshot(Box::new(snapshot(1, 3_605, 10))),
        Record::Snapshot(Box::new(snapshot(2, 3_665, 20))),
    ])
    .unwrap();
    db.write_snapshot_prunes(&[prune(&[2], PruneReason::BeyondKeep)])
        .unwrap();
    drop(db);
    let round = RoundId::from_str(ROUND).unwrap();

    assert_eq!(
        snapshots_of(&home, &round, Zone::Fixed(UtcOffset::UTC)),
        "  snapshot task-20261120-100000-aaaa number 2 at 1970-01-01 01:01:05, 20 bytes, pruned (beyond_keep)\n"
    );
}
