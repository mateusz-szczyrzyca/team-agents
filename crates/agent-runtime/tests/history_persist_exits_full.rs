//! The exits of runs are handed to the history's writer without waiting. When the writer is stuck and its queue is full,
//! the exits are dropped, counted as lost and reported once; the run that ends is not held back.

#[cfg(test)]
mod history_persist_exits_full {
    use std::num::{NonZeroU32, NonZeroUsize};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};

    use agent_core::cli::ActivityEvent;
    use agent_core::history::Record;
    use agent_core::ids::RunId;
    use agent_core::state::Timestamp;
    use agent_runtime::history::{
        Cause, History, PersistExitsError, Problem, Reporter, RunExitRecord, Setup, Store, WriteError,
    };
    use agent_runtime::process::ExitReport;

    /// A reporter that keeps what it was told.
    #[derive(Debug, Default)]
    struct Collecting(Mutex<Vec<Cause>>);

    impl Reporter for Collecting {
        fn report(&self, problem: &Problem) {
            self.0.lock().expect("a lock").push(problem.cause);
        }
    }

    /// A store whose first write waits until the test lets it go, after it said it was in the write.
    struct Stuck {
        /// Tells the test that the first write has started.
        entered: Sender<()>,
        /// Waits for the test; `None` once the gate has been passed.
        release: Option<Receiver<()>>,
    }

    impl Store for Stuck {
        fn write(&mut self, _records: &[Record]) -> Result<(), WriteError> {
            if let Some(release) = self.release.take() {
                self.entered.send(()).expect("the test listens");
                release.recv().expect("the test releases the store");
            }
            Ok(())
        }
    }

    /// A run id.
    fn run() -> RunId {
        "run-20261126-100000-r1r1".parse().expect("a run id")
    }

    /// The exit of the run, with the code `code`.
    fn exit(code: i32) -> Vec<RunExitRecord> {
        vec![RunExitRecord {
            run: run(),
            exit: ExitReport::Exited { code },
        }]
    }

    #[test]
    fn exits_handed_in_while_the_queue_is_full_are_dropped_counted_and_reported_once() {
        let (entered, entered_rx) = channel();
        let (release_tx, release) = channel();
        let reporter = Arc::new(Collecting::default());
        let setup = Setup {
            reporter: Arc::clone(&reporter) as Arc<dyn Reporter>,
            capacity: NonZeroUsize::new(1).expect("a capacity"),
        };
        let started = History::start(
            Stuck {
                entered,
                release: Some(release),
            },
            setup,
        )
        .expect("the history starts");
        started.history.record(Record::Step(Box::new(agent_core::history::Step {
            run: run(),
            number: NonZeroU32::new(1).expect("a number"),
            at: Timestamp::from_utc(time::UtcDateTime::from_unix_timestamp(1_795_000_001).expect("a time"))
                .expect("a timestamp"),
            event: ActivityEvent::Info("step".to_owned()),
        })));
        entered_rx.recv().expect("the writer is in its first write");
        started
            .history
            .persist_exits(exit(1))
            .expect("the queue has room for one job");

        let second = started.history.persist_exits(exit(2));
        let third = started.history.persist_exits(exit(3));

        assert!(matches!(second, Err(PersistExitsError::Full)));
        assert!(matches!(third, Err(PersistExitsError::Full)));
        assert_eq!(started.history.health().lost, 2);
        assert_eq!(*reporter.0.lock().expect("a lock"), [Cause::QueueFull]);
        release_tx.send(()).expect("the store is released");
        started.writer.close().expect("the writer closes");
    }
}
