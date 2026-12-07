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
use agent_runtime::history::{History, Problem, Reporter, Setup, Store, WriteError};

use super::support::at;

/// A reporter that keeps nothing: these tests look at the order of the calls only.
#[derive(Debug)]
struct Quiet;

impl Reporter for Quiet {
    fn report(&self, _problem: &Problem) {}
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
