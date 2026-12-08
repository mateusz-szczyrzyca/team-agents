//! The writer and the prunes of snapshots: a prune marks snapshots the history has, so the records handed in before it are
//! written before it, and a prune the queue cannot take is counted as lost, not waited for.

use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use agent_core::history::{Record, SnapshotRecord};
use agent_core::ids::{RoundId, TaskId};
use agent_core::snapshot_prune::{PruneReason, SnapshotPrune};
use agent_core::state::CommitId;
use agent_runtime::history::{Cause, RecordKind};
use agent_runtime::history::{History, Problem, Reporter, Setup, Store, WriteError};

use super::support::at;

/// A reporter that keeps nothing: these tests look at the order of the calls only.
#[derive(Debug)]
struct Quiet;

impl Reporter for Quiet {
    fn report(&self, _problem: &Problem) {}
}

/// A reporter that keeps the causes it is told of.
#[derive(Debug, Default)]
struct Causes(Mutex<Vec<Cause>>);

impl Reporter for Causes {
    fn report(&self, problem: &Problem) {
        self.0.lock().unwrap().push(problem.cause);
    }
}

/// A store that refuses every prune, as a database that cannot be written does.
#[derive(Debug)]
struct Refusing;

impl Store for Refusing {
    fn write(&mut self, _records: &[Record]) -> Result<(), WriteError> {
        Ok(())
    }

    fn write_snapshot_prunes(&mut self, _prunes: &[SnapshotPrune]) -> Result<(), WriteError> {
        Err(WriteError::Rule {
            record: RecordKind::Snapshot,
            rule: "the test store refuses the prunes",
        })
    }
}

/// A prune of `numbers` of the task of these tests.
fn prune_of(numbers: &[u32]) -> SnapshotPrune {
    SnapshotPrune {
        round: RoundId::from_str("round-20261120-100000-r1r1").unwrap(),
        task: TaskId::from_str("task-20261120-100000-aaaa").unwrap(),
        at: at(10, 0),
        numbers: numbers.to_vec(),
        reason: PruneReason::BeyondKeep,
    }
}

/// A setup with a queue of `capacity` jobs and the reporter given.
fn setup_with(reporter: Arc<dyn Reporter>, capacity: usize) -> Setup {
    Setup {
        reporter,
        capacity: NonZeroUsize::new(capacity).unwrap(),
    }
}

/// One call to the store, as the test sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    /// Records were written, this many.
    Records(usize),
    /// Prunes were written, this many.
    Prunes(usize),
}

/// A store whose first call of records waits until the test lets it go, and which keeps the order of its calls.
struct Ordered {
    /// The calls, in order.
    calls: Arc<Mutex<Vec<Call>>>,
    /// Tells the test that the first call has started.
    entered: Sender<()>,
    /// Waits for the test; `None` once passed.
    release: Option<Receiver<()>>,
}

impl Store for Ordered {
    fn write(&mut self, records: &[Record]) -> Result<(), WriteError> {
        if let Some(release) = self.release.take() {
            self.entered.send(()).unwrap();
            release.recv().unwrap();
        }
        self.calls.lock().unwrap().push(Call::Records(records.len()));
        Ok(())
    }

    fn write_snapshot_prunes(&mut self, prunes: &[SnapshotPrune]) -> Result<(), WriteError> {
        self.calls.lock().unwrap().push(Call::Prunes(prunes.len()));
        Ok(())
    }
}

fn snapshot(number: u32) -> Record {
    Record::Snapshot(Box::new(SnapshotRecord {
        round: RoundId::from_str("round-20261120-100000-r1r1").unwrap(),
        task: TaskId::from_str("task-20261120-100000-aaaa").unwrap(),
        number,
        at: at(i64::from(number), 0),
        commit: CommitId::from_str(&"c".repeat(40)).unwrap(),
        head: CommitId::from_str(&"d".repeat(40)).unwrap(),
        bytes: 1,
    }))
}

#[test]
fn records_handed_in_before_a_prune_are_written_before_it() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (entered, entered_rx) = channel();
    let (release_tx, release) = channel();
    let store = Ordered {
        calls: Arc::clone(&calls),
        entered,
        release: Some(release),
    };
    let setup = Setup {
        reporter: Arc::new(Quiet) as Arc<dyn Reporter>,
        capacity: NonZeroUsize::new(64).unwrap(),
    };
    let started = History::start(store, setup).unwrap();
    started.history.record(snapshot(1));
    entered_rx.recv().unwrap();

    started.history.record(snapshot(2));
    started.history.write_snapshot_prunes(vec![SnapshotPrune {
        round: RoundId::from_str("round-20261120-100000-r1r1").unwrap(),
        task: TaskId::from_str("task-20261120-100000-aaaa").unwrap(),
        at: at(10, 0),
        numbers: vec![1],
        reason: PruneReason::BeyondKeep,
    }]);
    release_tx.send(()).unwrap();
    started.history.flush();

    assert_eq!(
        *calls.lock().unwrap(),
        [Call::Records(1), Call::Records(1), Call::Prunes(1)]
    );
    started.writer.close().unwrap();
}

#[test]
fn a_prune_the_queue_cannot_take_is_counted_as_lost_and_reported_as_a_full_queue() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (entered, entered_rx) = channel();
    let (release_tx, release) = channel();
    let store = Ordered {
        calls: Arc::clone(&calls),
        entered,
        release: Some(release),
    };
    let reporter = Arc::new(Causes::default());
    let started = History::start(store, setup_with(Arc::clone(&reporter) as Arc<dyn Reporter>, 1)).unwrap();
    started.history.record(snapshot(1));
    entered_rx.recv().unwrap();
    // The writer is stuck in its first call: the queue has room for one job, which the first prune takes.
    started.history.write_snapshot_prunes(vec![prune_of(&[1])]);

    started.history.write_snapshot_prunes(vec![prune_of(&[1, 2])]);

    assert_eq!(started.history.health().lost, 1);
    assert_eq!(*reporter.0.lock().unwrap(), [Cause::QueueFull]);
    release_tx.send(()).unwrap();
    started.history.flush();
    assert_eq!(*calls.lock().unwrap(), [Call::Records(1), Call::Prunes(1)]);
    started.writer.close().unwrap();
}

#[test]
fn a_prune_handed_in_after_the_writer_stopped_is_counted_as_lost_and_reported_as_unavailable() {
    let reporter = Arc::new(Causes::default());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (entered, _entered_rx) = channel();
    let (_release_tx, release) = channel::<()>();
    let store = Ordered {
        calls,
        entered,
        release: Some(release),
    };
    let started = History::start(store, setup_with(Arc::clone(&reporter) as Arc<dyn Reporter>, 8)).unwrap();
    started.writer.close().unwrap();

    started.history.write_snapshot_prunes(vec![prune_of(&[1, 2])]);

    assert_eq!(started.history.health().lost, 1);
    assert_eq!(*reporter.0.lock().unwrap(), [Cause::Unavailable]);
}

#[test]
fn a_prune_the_store_refuses_is_counted_as_lost_and_reported_with_its_write_cause() {
    let reporter = Arc::new(Causes::default());
    let started = History::start(Refusing, setup_with(Arc::clone(&reporter) as Arc<dyn Reporter>, 8)).unwrap();

    started
        .history
        .write_snapshot_prunes(vec![prune_of(&[1]), prune_of(&[2, 3])]);
    started.history.flush();

    assert_eq!(started.history.health().lost, 2);
    let causes = reporter.0.lock().unwrap().clone();
    assert!(matches!(causes.as_slice(), [Cause::Write(_)]), "{causes:?}");
    started.writer.close().unwrap();
}

#[test]
fn a_history_without_a_writer_counts_a_prune_as_lost() {
    let reporter = Arc::new(Causes::default());
    let error = std::io::Error::other("the database cannot be opened");
    let history = History::unavailable(&error, Arc::clone(&reporter) as Arc<dyn Reporter>);

    history.write_snapshot_prunes(vec![prune_of(&[1])]);

    assert_eq!(history.health().lost, 1);
    assert_eq!(*reporter.0.lock().unwrap(), [Cause::Unavailable]);
}

#[test]
fn an_empty_list_of_prunes_is_nothing_to_write_and_loses_nothing() {
    let reporter = Arc::new(Causes::default());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (entered, _entered_rx) = channel();
    let store = Ordered {
        calls: Arc::clone(&calls),
        entered,
        release: None,
    };
    let started = History::start(store, setup_with(Arc::clone(&reporter) as Arc<dyn Reporter>, 8)).unwrap();

    started.history.write_snapshot_prunes(Vec::new());
    started.history.flush();

    assert_eq!(started.history.health().lost, 0);
    assert!(calls.lock().unwrap().is_empty());
    assert!(reporter.0.lock().unwrap().is_empty());
    started.writer.close().unwrap();
}
