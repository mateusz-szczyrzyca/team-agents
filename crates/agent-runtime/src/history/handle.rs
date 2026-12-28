//! The handle every part of the daemon records through, and the thread behind it that writes.
//!
//! Recording never stops or delays the work: a record is put on a bounded queue and the caller goes on. When it cannot be
//! kept — the queue is full, the database cannot be written or opened — it is counted as lost, and the cause is reported
//! once. One thread writes, a record or a batch of the queue per transaction.

mod room;
pub use room::RoomAppendError;

mod persist;
pub use persist::PersistLogError;

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::future::Future;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use agent_core::cli::{ActivityEvent, SessionId};
use agent_core::history::{
    EventRecord, HistoryEvent, HistoryHealth, HistoryState, LostCause, LostKind, Record, RecordKind, RunSession, Step,
};
use agent_core::ids::{Clock, RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::CliKind;
use agent_core::log::{LogEvent, LogRecord};
use agent_core::state::Timestamp;

use super::db::Store;
use super::error::{CloseError, StartError, WriteError, WriteKind};
use super::redact::Redactor;
use crate::process::error_chain;

/// What can go wrong when persisting the usage of runs to history.
#[derive(Debug, thiserror::Error)]
pub enum PersistUsageError {
    /// The database writer is unavailable or stopped.
    #[error("history writer is unavailable")]
    Unavailable,
    /// The writer's queue was full: the usage was dropped and reported.
    #[error("history writer queue is full; the usage was dropped")]
    Full,
}

/// What can go wrong when persisting the exits of runs to history.
#[derive(Debug, thiserror::Error)]
pub enum PersistExitsError {
    /// The database writer is unavailable or stopped.
    #[error("history writer is unavailable")]
    Unavailable,
    /// The writer's queue was full: the exit was dropped and reported.
    #[error("history writer queue is full; the exit was dropped")]
    Full,
}

/// What can go wrong when persisting judgements to history.
#[derive(Debug, thiserror::Error)]
pub enum PersistJudgementsError {
    /// The database writer is unavailable or stopped.
    #[error("history writer is unavailable")]
    Unavailable,
    /// Writing to the database failed.
    #[error(transparent)]
    Write(#[from] WriteError),
    /// The blocking persistence task failed.
    #[error("judgement persistence task failed")]
    Task(#[from] tokio::task::JoinError),
    /// The persistence acknowledgement was dropped before receipt.
    #[error("judgement persistence acknowledgement was dropped")]
    Acknowledged(#[from] tokio::sync::oneshot::error::RecvError),
}

/// Result of handing a job to the database writer queue.
#[derive(Debug, PartialEq, Eq)]
enum QueueOutcome {
    /// The job was placed in the queue.
    Enqueued,
    /// The writer channel has closed or disconnected.
    Closed,
}

/// How many records may wait for the writer, unless the setup says otherwise.
pub const DEFAULT_QUEUE: NonZeroUsize = NonZeroUsize::new(4096).unwrap();

/// The most records one transaction holds: a burst is written in a few transactions, not in one that holds the lock of
/// the database for as long as the burst is.
const MAX_BATCH: usize = 256;

/// What can go wrong with the history, as the reporter is told: one cause is reported once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display)]
pub enum Cause {
    /// Retention failed; work continues and cleanup can be retried.
    #[strum(serialize = "retention")]
    Retention,

    /// The queue was full: the writer is slower than the work.
    #[strum(serialize = "queue_full")]
    QueueFull,
    /// There is no database to write to: it could not be opened, is of a newer version, or the writer has stopped.
    #[strum(serialize = "unavailable")]
    Unavailable,
    /// A write failed in this way.
    #[strum(to_string = "write_{0}")]
    Write(WriteKind),
    /// A record or its launch head could not be captured.
    #[strum(to_string = "capture_{0}")]
    Capture(CaptureKind),
    /// An event could not be built from the daemon's state.
    #[strum(serialize = "capture_event")]
    CaptureEvent,
    /// A known credential occurs in an identity that cannot safely be replaced.
    #[strum(serialize = "secret_identity")]
    SecretIdentity,
}

/// The snapshot that failed before a record could reach the writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display)]
pub enum CaptureKind {
    /// The launch record lacks its starting commit.
    #[strum(serialize = "head")]
    Head,
    /// The changes record could not be built.
    #[strum(serialize = "changes")]
    Changes,
    /// The gate record could not be built after the command ran.
    #[strum(serialize = "gate")]
    Gate,
    /// A questions file could not be read.
    #[strum(serialize = "questions")]
    Questions,
    /// The clock could not give a valid timestamp for an event.
    #[strum(serialize = "clock")]
    Clock,
}

/// The tracing target of [`TracingReporter`]'s warning. The history layer keeps the records of this target on `stderr`
/// only: a record of a lost record that went into the history could be lost again and be told again.
pub(super) const REPORTER_TARGET: &str = module_path!();

/// A problem of the history, for the reporter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// What kind of problem it is; each kind is reported once.
    pub cause: Cause,
    /// What happened, with the chain of causes.
    pub detail: String,
}

/// Where the problems of the history are told: standard error in the daemon.
pub trait Reporter: Send + Sync + fmt::Debug + 'static {
    /// Tells `problem`. Called once for each [`Cause`].
    fn report(&self, problem: &Problem);
}

/// The reporter of the daemon: a warning in its log, which goes to standard error.
#[derive(Debug, Clone, Copy, Default)]
pub struct TracingReporter;

impl Reporter for TracingReporter {
    fn report(&self, problem: &Problem) {
        // The event makes the line a recognised record: the history layer writes it with its time on `stderr`.
        tracing::warn!(
            target: REPORTER_TARGET,
            event = LogEvent::HistoryRecordIncomplete.as_str(),
            cause = %problem.cause,
            detail = %problem.detail,
            "the history cannot keep some records: the work goes on, the records are counted as lost (agent status)"
        );
    }
}

/// What the writer is set up with.
#[derive(Debug, Clone)]
pub struct Setup {
    /// Where problems are told.
    pub reporter: Arc<dyn Reporter>,
    /// How many records may wait.
    pub capacity: NonZeroUsize,
}

/// How a wait for the writer ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flush {
    /// Everything handed in before was written or counted as lost, or the history has no writer to wait for.
    Done,
    /// The writer did not answer in time, or its queue had no room for the question: the records may not be written yet.
    TimedOut,
}

/// Where the writer says that a flush is done: a thread that waits for it, or a task of the runtime.
enum FlushAnswer {
    /// A thread blocks on the receiving end.
    Blocking(SyncSender<()>),
    /// A task awaits the receiving end.
    Waiting(tokio::sync::oneshot::Sender<()>),
}

impl FlushAnswer {
    /// Tells the one who flushes that everything before it is written; `false` when it gave up waiting.
    fn answer(self) -> bool {
        match self {
            Self::Blocking(sender) => sender.send(()).is_ok(),
            Self::Waiting(sender) => sender.send(()).is_ok(),
        }
    }
}

/// What the queue carries.
enum Job {
    /// Sanitized outside-call row.
    Call(super::CallRecord),
    /// Independent daily outside-call cutoff.
    RetainCalls(agent_core::state::Timestamp),
    /// Scheduled cleanup, ordered after records already handed in.
    Retain(super::Retention),

    /// A record to write.
    Record(Record),
    /// A daemon log entry to write.
    Log(LogRecord),
    /// A required log transaction with acknowledgement before destructive work.
    PersistLog {
        /// Entry to redact and persist.
        record: LogRecord,
        /// Receives the database outcome.
        ack: tokio::sync::oneshot::Sender<Result<(), PersistLogError>>,
    },
    /// Reads of a task's plan to write.
    Plans(Vec<super::plans::PlanRecord>),
    /// Prunes of snapshots to write: marks on the rows of snapshots the records before it wrote.
    SnapshotPrunes(Vec<agent_core::snapshot_prune::SnapshotPrune>),
    /// The usage of runs to write. The caller does not wait for the answer: the writer reports a refused write itself.
    PersistUsage {
        /// The usage records to write.
        records: Vec<super::usage::RunUsageRecord>,
        /// Channel for the write outcome; its receiver is dropped at once by the caller of the engine.
        ack: tokio::sync::oneshot::Sender<Result<(), WriteError>>,
    },
    /// The exits of runs to write. The caller does not wait for the answer: the writer reports a refused write itself.
    PersistExits {
        /// The exit records to write.
        records: Vec<super::exits::RunExitRecord>,
        /// Channel for the write outcome; its receiver is dropped at once by the caller of the engine.
        ack: tokio::sync::oneshot::Sender<Result<(), WriteError>>,
    },
    /// Judgements of a task's plan steps to write, with awaited confirmation.
    PersistJudgements {
        /// The judgement records to write.
        records: Vec<super::judgements::JudgementRecord>,
        /// Channel to confirm the write outcome.
        ack: tokio::sync::oneshot::Sender<Result<(), WriteError>>,
    },
    /// The writer is to answer on this channel when everything before it is written.
    Flush(FlushAnswer),
    /// The writer is to stop.
    Close,
}

/// What every clone of the handle shares.
struct Shared {
    /// How many records were handed in and are not in the database.
    lost: AtomicU64,
    /// Credentials removed on the writer thread before persistence.
    redactor: Mutex<Redactor>,
    /// Optional sink for fallback lines on `stderr` in tests.
    stderr_sink: Mutex<Option<super::log::StderrSink>>,
    /// Whether records are being written.
    state: Mutex<HistoryState>,
    /// The causes already reported.
    reported: Mutex<BTreeSet<Cause>>,
    /// The daemon-log causes already reported directly to `stderr`.
    reported_log: Mutex<BTreeSet<Cause>>,
    /// The number the next step of each run that is going gets, less one: how many steps it has had.
    steps: Mutex<HashMap<RunId, u32>>,
    /// Where problems are told.
    reporter: Arc<dyn Reporter>,
    /// Latest observed session and sequence number of each active run.
    sessions: Mutex<HashMap<RunId, (SessionId, u32)>>,
    /// Active runs' team, task, rounds, and start time for run-scoped capture loss notes.
    runs: Mutex<HashMap<RunId, ActiveRun>>,
}

/// The team, task, rounds, and start time of an active run.
type ActiveRun = (TeamId, TaskId, Vec<RoundId>, Timestamp);

/// The data behind `mutex`. A thread that panicked while it held the lock did at most one insert, one removal or one
/// copy, so the data is consistent whatever happened: the poison is not an error here.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// A shared state in `state`, with `reporter`.
    fn new(state: HistoryState, reporter: Arc<dyn Reporter>, redactor: Redactor) -> Arc<Self> {
        Arc::new(Self {
            lost: AtomicU64::new(0),
            redactor: Mutex::new(redactor),
            stderr_sink: Mutex::new(None),
            state: Mutex::new(state),
            reported: Mutex::new(BTreeSet::new()),
            reported_log: Mutex::new(BTreeSet::new()),
            steps: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            runs: Mutex::new(HashMap::new()),
            reporter,
        })
    }

    /// Counts `records` as lost.
    fn lose(&self, records: u64) {
        self.lost.fetch_add(records, Ordering::Relaxed);
    }

    /// Reports `cause` with `detail`, unless it was reported before.
    fn report(&self, cause: Cause, detail: impl FnOnce() -> String) {
        let first = locked(&self.reported).insert(cause);
        if first {
            let detail = locked(&self.redactor).text(&detail());
            self.reporter.report(&Problem { cause, detail });
        }
    }

    /// Writes `line` to the configured fallback sink or directly to `stderr`.
    fn write_stderr(&self, line: &str) {
        let sink = locked(&self.stderr_sink).clone();
        if let Some(sink) = sink {
            sink(line);
        } else if std::io::Write::write_all(&mut std::io::stderr(), format!("{line}\n").as_bytes()).is_err() {
            // Best-effort fallback to stderr when history.db cannot keep a log entry.
        }
    }

    /// Reports a dropped or failed daemon-log entry directly to `stderr` once per [`Cause`], without re-entering
    /// `tracing` or incrementing [`Self::lost`].
    fn report_log(&self, cause: Cause, detail: impl FnOnce() -> String) {
        let first = locked(&self.reported_log).insert(cause);
        if first {
            let detail = locked(&self.redactor).text(&detail());
            self.write_stderr(&format!("the history cannot keep a log entry: {detail}"));
        }
    }

    /// Counts a write that failed and reports why, once for each kind of failure.
    fn lose_to(&self, records: u64, error: &WriteError) {
        self.lose(records);
        self.report(Cause::Write(error.kind()), || error_chain(error));
    }
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("lost", &self.lost.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// The handle records go through. Cheap to clone; every clone feeds the same queue.
#[derive(Debug, Clone)]
pub struct History {
    /// What the clones share.
    shared: Arc<Shared>,
    /// The queue; `None` when there is nobody to write.
    queue: Option<SyncSender<Job>>,
}

/// A started writer and the handle to it.
#[derive(Debug)]
pub struct Started {
    /// The handle.
    pub history: History,
    /// The writer, to close at the end.
    pub writer: Writer,
}

/// The thread that writes.
#[derive(Debug)]
pub struct Writer {
    /// The thread.
    thread: JoinHandle<()>,
    /// The queue, to tell it to stop.
    queue: SyncSender<Job>,
}

impl Writer {
    /// Writes what is queued, stops the thread and waits for it. Call it when everything that records has ended: a record
    /// handed in afterwards is counted as lost.
    ///
    /// # Errors
    /// [`CloseError::Panicked`] when the thread panicked, [`CloseError::Gone`] when it had stopped already.
    pub fn close(self) -> Result<(), CloseError> {
        let told = self.queue.send(Job::Close);
        // A thread that panicked carries a payload that is not an error: there is nothing to keep of it.
        if self.thread.join().is_err() {
            return Err(CloseError::Panicked);
        }
        // The queue is closed when the thread stopped before it was told to: the send gave the job back.
        if told.is_err() {
            return Err(CloseError::Gone);
        }
        Ok(())
    }
}

impl History {
    /// Hands `records` of judgements of a task's plan steps to the history and awaits confirmation of commit.
    ///
    /// # Errors
    /// Returns [`PersistJudgementsError`] if the history writer is unavailable or the write fails.
    pub async fn persist_judgements(
        &self,
        records: Vec<super::judgements::JudgementRecord>,
    ) -> Result<(), PersistJudgementsError> {
        if records.is_empty() {
            return Ok(());
        }
        let Some(queue) = self.queue.clone() else {
            return Err(PersistJudgementsError::Unavailable);
        };
        let (ack, rx) = tokio::sync::oneshot::channel();
        let outcome = tokio::task::spawn_blocking(move || match queue.send(Job::PersistJudgements { records, ack }) {
            Ok(()) => QueueOutcome::Enqueued,
            Err(_) => QueueOutcome::Closed,
        })
        .await?;
        if outcome == QueueOutcome::Closed {
            return Err(PersistJudgementsError::Unavailable);
        }
        rx.await?.map_err(PersistJudgementsError::Write)
    }

    /// Hands the usage of runs to the history's writer without waiting for the commit: the usage is informational, so
    /// a write the database refuses is reported by the writer, not to the caller.
    ///
    /// # Errors
    /// Returns [`PersistUsageError`] if the history writer is unavailable or its queue is full.
    pub fn persist_usage(&self, records: Vec<super::usage::RunUsageRecord>) -> Result<(), PersistUsageError> {
        if records.is_empty() {
            return Ok(());
        }
        let Some(queue) = self.queue.clone() else {
            return Err(PersistUsageError::Unavailable);
        };
        // Not awaited: the usage is informational, so the run that ends does not wait for its commit. A dropped
        // answer is the writer's to ignore; the writer logs what it could not write.
        let (ack, _answer) = tokio::sync::oneshot::channel();
        // Not blocking: a full queue drops the usage of the runs with a report, as the other records do.
        match queue.try_send(Job::PersistUsage { records, ack }) {
            Ok(()) => {}
            Err(TrySendError::Full(Job::PersistUsage { records, .. })) => {
                self.shared.lose(count(records.len()));
                self.shared.report(Cause::QueueFull, || {
                    "the writer of the history is slower than the work: the usage of runs is dropped while its queue is full"
                        .to_owned()
                });
                return Err(PersistUsageError::Full);
            }
            Err(TrySendError::Disconnected(Job::PersistUsage { records, .. })) => {
                self.shared.lose(count(records.len()));
                self.stopped();
                return Err(PersistUsageError::Unavailable);
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                return Err(PersistUsageError::Unavailable);
            }
        }
        Ok(())
    }

    /// Hands the exits of runs to the history's writer without waiting for the commit: an exit is informational, so a
    /// write the database refuses is reported by the writer, not to the caller.
    ///
    /// # Errors
    /// Returns [`PersistExitsError`] if the history writer is unavailable or its queue is full.
    pub fn persist_exits(&self, records: Vec<super::exits::RunExitRecord>) -> Result<(), PersistExitsError> {
        if records.is_empty() {
            return Ok(());
        }
        let Some(queue) = self.queue.clone() else {
            return Err(PersistExitsError::Unavailable);
        };
        // Not awaited: the exit is informational, so the run that ends does not wait for its commit. A dropped
        // answer is the writer's to ignore; the writer logs what it could not write.
        let (ack, _answer) = tokio::sync::oneshot::channel();
        // Not blocking: a full queue drops the exits of the runs with a report, as the other records do.
        match queue.try_send(Job::PersistExits { records, ack }) {
            Ok(()) => {}
            Err(TrySendError::Full(Job::PersistExits { records, .. })) => {
                self.shared.lose(count(records.len()));
                self.shared.report(Cause::QueueFull, || {
                    "the writer of the history is slower than the work: the exits of runs are dropped while its queue is full"
                        .to_owned()
                });
                return Err(PersistExitsError::Full);
            }
            Err(TrySendError::Disconnected(Job::PersistExits { records, .. })) => {
                self.shared.lose(count(records.len()));
                self.stopped();
                return Err(PersistExitsError::Unavailable);
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                return Err(PersistExitsError::Unavailable);
            }
        }
        Ok(())
    }

    /// A handle that records nothing and loses nothing: `[history] enabled = false`.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            shared: Shared::new(HistoryState::Disabled, Arc::new(TracingReporter), Redactor::default()),
            queue: None,
        }
    }

    /// A handle for a history whose database or writer cannot start: every record is counted as lost. The reason is reported once.
    #[must_use]
    pub fn unavailable(error: &impl std::error::Error, reporter: Arc<dyn Reporter>) -> Self {
        let reason = error_chain(error);
        let shared = Shared::new(
            HistoryState::Unavailable { reason: reason.clone() },
            reporter,
            Redactor::default(),
        );
        shared.report(Cause::Unavailable, || reason);
        Self { shared, queue: None }
    }

    /// Starts the writer thread for `store`.
    ///
    /// # Errors
    /// [`StartError`] when the thread cannot be started.
    pub fn start(store: impl Store, setup: Setup) -> Result<Started, StartError> {
        Self::start_with_secrets(store, setup, agent_core::config::Secrets::default())
    }

    /// Starts a writer that redacts known secret values before persistence.
    ///
    /// # Errors
    /// [`StartError`] when the writer thread cannot start.
    pub fn start_with_secrets(
        store: impl Store,
        setup: Setup,
        secrets: agent_core::config::Secrets,
    ) -> Result<Started, StartError> {
        let shared = Shared::new(HistoryState::Writing, setup.reporter, Redactor::new(secrets));
        let (queue, jobs) = sync_channel(setup.capacity.get());
        let writing = Arc::clone(&shared);
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let thread = std::thread::Builder::new()
            .name("history-writer".to_owned())
            .spawn(move || tracing::dispatcher::with_default(&dispatch, || write_jobs(store, &jobs, &writing)))
            .map_err(StartError)?;
        Ok(Started {
            history: Self {
                shared,
                queue: Some(queue.clone()),
            },
            writer: Writer { thread, queue },
        })
    }

    /// Attaches runtime credentials before a run or owner-file effect can expose them.
    pub fn use_runtime_secrets(&self, secrets: crate::control_tokens::RuntimeSecrets) {
        locked(&self.shared.redactor).runtime = secrets;
    }

    /// Configures the redactor and optional `stderr` sink used when daemon log entries fall back to `stderr`.
    /// Credentials registered before the call stay redacted.
    /// The history keeps the run credentials it already has: they join the incoming set, and the history then uses
    /// that set itself, so a credential registered in it later is redacted here too.
    pub(super) fn configure_log_fallback(&self, redactor: Redactor, sink: Option<super::log::StderrSink>) {
        let mut current = locked(&self.shared.redactor);
        for token in current.runtime.snapshot() {
            redactor.runtime.register(&token);
        }
        *current = redactor;
        *locked(&self.shared.stderr_sink) = sink;
    }

    /// Hands `record` to the writer. Never waits.
    pub fn record(&self, record: Record) {
        let Some(queue) = &self.queue else {
            self.lose_without_writer();
            return;
        };
        if let Record::Run(run) = &record {
            locked(&self.shared.runs).insert(
                run.run.clone(),
                (run.team.clone(), run.task.clone(), run.rounds.clone(), run.at),
            );
        }
        match queue.try_send(Job::Record(record)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.shared.lose(1);
                self.shared.report(Cause::QueueFull, || {
                    "the writer of the history is slower than the work: records are dropped while its queue is full"
                        .to_owned()
                });
            }
            Err(TrySendError::Disconnected(_)) => {
                self.shared.lose(1);
                self.stopped();
            }
        }
    }

    /// Schedules removal of outside calls strictly before the cutoff.
    pub fn retain_calls(&self, before: agent_core::state::Timestamp) {
        self.send_call_job(Job::RetainCalls(before));
    }

    /// Queues a sanitized outside call without writing it to daemon logs or stderr.
    pub(crate) fn record_call(&self, record: super::CallRecord) {
        self.send_call_job(Job::Call(record));
    }

    /// Queue loss is reported, but must never change the external command's result.
    fn send_call_job(&self, job: Job) {
        if self.is_disabled() {
            return;
        }
        let Some(queue) = &self.queue else {
            self.shared.report_log(Cause::Unavailable, || {
                "outside call dropped: history unavailable".to_owned()
            });
            return;
        };
        match queue.try_send(job) {
            Ok(()) => (),
            Err(TrySendError::Full(_)) => self.shared.report_log(Cause::QueueFull, || {
                "outside call job dropped: history queue full".to_owned()
            }),
            Err(TrySendError::Disconnected(_)) => self.shared.report_log(Cause::Unavailable, || {
                "outside call job dropped: history writer stopped".to_owned()
            }),
        }
    }

    /// Hands a daemon log `record` to the writer without counting drops in [`HistoryHealth::lost`].
    pub fn record_log(&self, record: LogRecord) {
        if self.is_disabled() {
            return;
        }
        let Some(queue) = &self.queue else {
            self.shared
                .report_log(Cause::Unavailable, || "the history database is unavailable".to_owned());
            return;
        };
        match queue.try_send(Job::Log(record)) {
            Err(TrySendError::Full(Job::Log(_))) => {
                self.shared.report_log(Cause::QueueFull, || {
                    "the writer of the history is slower than the work: log entries are dropped while its queue is full"
                        .to_owned()
                });
            }
            Err(TrySendError::Disconnected(Job::Log(_))) => {
                self.shared.report_log(Cause::Unavailable, || {
                    "the writer of the history has stopped".to_owned()
                });
            }
            Ok(()) | Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }

    /// Capture one record only while a writer is available. An unavailable history counts it as lost without polling
    /// the capture future; a disabled history does neither. Capture failures do not fail the model's work.
    pub async fn record_captured<E: std::error::Error>(
        &self,
        run: &RunId,
        kind: CaptureKind,
        clock: &impl Clock,
        capture: impl Future<Output = Result<Record, E>>,
    ) {
        if !self.is_writing() {
            self.lose_without_writer();
            return;
        }
        match capture.await {
            Ok(record) => self.record(record),
            Err(error) => self.capture_run_failed(run, kind, clock, &error),
        }
    }

    /// Counts a failed run snapshot, reports its cause once, and queues a round-linked loss note when the history is writing.
    pub fn capture_run_failed(
        &self,
        run: &RunId,
        kind: CaptureKind,
        clock: &impl Clock,
        error: &impl std::error::Error,
    ) {
        self.capture_failed(kind, error);
        let Some((team, task, rounds, start_at)) = locked(&self.shared.runs)
            .get(run)
            .cloned()
            .filter(|_| self.is_writing())
        else {
            return;
        };
        let (what, cause) = match kind {
            CaptureKind::Head => (LostKind::Record(RecordKind::Launch), LostCause::CaptureHead),
            CaptureKind::Changes | CaptureKind::Gate | CaptureKind::Questions | CaptureKind::Clock => {
                (LostKind::Record(RecordKind::Changes), LostCause::CaptureChanges)
            }
        };
        let at = Timestamp::now(clock).unwrap_or(start_at);
        self.record(Record::Event(Box::new(EventRecord {
            at,
            team,
            rounds,
            event: HistoryEvent::Lost {
                task: Some(task),
                what,
                cause,
                detail: error_chain(error),
            },
        })));
    }

    /// Count a failed snapshot (including an incomplete launch) and report its cause once.
    pub fn capture_failed(&self, kind: CaptureKind, error: &impl std::error::Error) {
        if !self.is_disabled() {
            self.shared.lose(1);
            self.shared.report(Cause::Capture(kind), || error_chain(error));
        }
    }

    /// Counts an event that could not be built from the daemon's state and reports its cause once.
    pub fn capture_event_failed(&self, error: &impl std::error::Error) {
        if !self.is_disabled() {
            self.shared.lose(1);
            self.shared.report(Cause::CaptureEvent, || error_chain(error));
        }
    }

    /// Counts one record that could not be built before reaching the queue, unless the history is disabled.
    pub fn record_lost(&self) {
        if !self.is_disabled() {
            self.shared.lose(1);
        }
    }

    /// Whether snapshot work has a writer to receive it. An unavailable history must not run Git just to discard it.
    #[must_use]
    pub fn is_writing(&self) -> bool {
        matches!(*locked(&self.shared.state), HistoryState::Writing)
    }

    /// Counts a record handed to a history that has no writer: lost when the history is broken, nothing when it is off.
    fn lose_without_writer(&self) {
        if matches!(*locked(&self.shared.state), HistoryState::Unavailable { .. }) {
            self.shared.lose(1);
        }
    }

    /// Notes that the writer is gone: a record that reaches it is lost, and the history says so.
    fn stopped(&self) {
        let reason = "the writer of the history has stopped".to_owned();
        *locked(&self.shared.state) = HistoryState::Unavailable { reason: reason.clone() };
        self.shared.report(Cause::Unavailable, || reason);
    }

    /// Records that a run's session searched code without Serena and was reminded at the step and count given. A run the
    /// history was not told of is counted as lost: the record carries the team and the rounds the run started with.
    pub fn serena_reminded(
        &self,
        run: &RunId,
        task: &TaskId,
        cli: CliKind,
        searches: u64,
        step: u32,
        clock: &impl Clock,
    ) {
        if self.is_disabled() {
            return;
        }
        let (team, rounds) = locked(&self.shared.runs).get(run).map_or_else(
            || (None, Vec::new()),
            |(team, _, rounds, _)| (Some(team.clone()), rounds.clone()),
        );
        let Some(team) = team else {
            self.shared.lose(1);
            return;
        };
        let at = match Timestamp::now(clock) {
            Ok(at) => at,
            Err(error) => {
                self.shared.lose(1);
                self.shared
                    .report(Cause::Write(WriteKind::Encoding), || error_chain(&error));
                return;
            }
        };
        self.record(Record::Event(Box::new(EventRecord {
            at,
            team,
            rounds,
            event: HistoryEvent::SerenaReminded {
                task: task.clone(),
                run: run.clone(),
                searches,
                step,
                cli,
            },
        })));
    }

    /// Records a step of `run`, numbering it after the steps of the run recorded before, and returns its number; none
    /// when the step is lost, so that nothing can be paired with it.
    pub fn step(&self, run: &RunId, at: Timestamp, event: ActivityEvent) -> Option<NonZeroU32> {
        if self.queue.is_none() {
            self.lose_without_writer();
            return None;
        }
        let numbered = {
            let mut steps = locked(&self.shared.steps);
            let had = steps.entry(run.clone()).or_insert(0);
            had.checked_add(1).inspect(|next| *had = *next)
        };
        let Some(number) = numbered.and_then(NonZeroU32::new) else {
            // Four billion steps of one run: the number cannot be kept, so the step is not either.
            self.shared.lose(1);
            return None;
        };
        self.record(Record::Step(Box::new(Step {
            run: run.clone(),
            number,
            at,
            event,
        })));
        Some(number)
    }

    /// Records a changed session immediately, even when its notification has no activity event.
    pub(crate) fn session(&self, run: &RunId, session: &SessionId, clock: &impl Clock) {
        if self.is_disabled() {
            return;
        }
        let number = {
            let mut sessions = locked(&self.shared.sessions);
            let previous = sessions.get(run);
            if previous.is_some_and(|(known, _)| known == session) {
                return;
            }
            let next = previous.map_or(Some(1), |(_, n)| n.checked_add(1));
            // Remember an observation even if its record is lost; duplicate notifications are not new records.
            sessions.insert(run.clone(), (session.clone(), next.unwrap_or(u32::MAX)));
            next.and_then(NonZeroU32::new)
        };
        let Some(number) = number else {
            self.shared.lose(1);
            self.shared.report(Cause::Write(WriteKind::Encoding), || {
                "the run has exhausted its session sequence numbers".to_owned()
            });
            return;
        };
        let at = match Timestamp::now(clock) {
            Ok(at) => at,
            Err(error) => {
                // History failure must not fail the run; retain the loss and report its cause.
                self.shared.lose(1);
                self.shared
                    .report(Cause::Write(WriteKind::Encoding), || error_chain(&error));
                return;
            }
        };
        let stored_session = match session.as_str().parse() {
            Ok(session) => session,
            Err(error) => {
                self.shared.lose(1);
                self.shared
                    .report(Cause::Write(WriteKind::Encoding), || error_chain(&error));
                return;
            }
        };
        self.record(Record::Session(Box::new(RunSession {
            run: run.clone(),
            number,
            at,
            session: stored_session,
        })));
    }

    /// Forgets the numbering of the steps and sessions of `run`, which has ended.
    pub fn finish_run(&self, run: &RunId) {
        locked(&self.shared.steps).remove(run);
        locked(&self.shared.sessions).remove(run);
        locked(&self.shared.runs).remove(run);
    }

    /// Queues retention on the sole database writer without blocking work.
    pub fn retain(&self, request: super::Retention) {
        let Some(queue) = &self.queue else {
            return;
        };
        match queue.try_send(Job::Retain(request)) {
            Ok(()) => (),
            Err(TrySendError::Full(_)) => self.shared.report(Cause::Retention, || {
                "retention deferred: history queue is full".to_owned()
            }),
            Err(TrySendError::Disconnected(_)) => self.shared.report(Cause::Retention, || {
                "retention deferred: history writer has stopped".to_owned()
            }),
        }
    }

    /// Hands the `prunes` of snapshots to the writer; never waits.
    pub fn write_snapshot_prunes(&self, prunes: Vec<agent_core::snapshot_prune::SnapshotPrune>) {
        if prunes.is_empty() {
            return;
        }
        let Some(queue) = &self.queue else {
            self.shared.lose(count(prunes.len()));
            return;
        };
        match queue.try_send(Job::SnapshotPrunes(prunes)) {
            Ok(()) => {}
            Err(TrySendError::Full(Job::SnapshotPrunes(prunes))) => {
                self.shared.lose(count(prunes.len()));
                self.shared.report(Cause::QueueFull, || {
                    "the writer of the history is slower than the work: prunes of snapshots are dropped while its queue is full"
                        .to_owned()
                });
            }
            Err(TrySendError::Disconnected(Job::SnapshotPrunes(prunes))) => {
                self.shared.lose(count(prunes.len()));
                self.stopped();
            }
            // Only `Job::SnapshotPrunes` is sent here, so another job comes back as the one it was and counts as one.
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => self.shared.lose(1),
        }
    }

    /// Hands the plan `records` to the writer unless they are the task's last ones; never waits.
    pub fn write_plans(&self, records: Vec<super::plans::PlanRecord>) {
        if records.is_empty() {
            return;
        }
        let Some(queue) = &self.queue else {
            self.shared.lose(count(records.len()));
            return;
        };
        match queue.try_send(Job::Plans(records)) {
            Ok(()) => {}
            Err(TrySendError::Full(Job::Plans(records))) => {
                self.shared.lose(count(records.len()));
                self.shared.report(Cause::QueueFull, || {
                    "the writer of the history is slower than the work: plan versions are dropped while its queue is full"
                        .to_owned()
                });
            }
            Err(TrySendError::Disconnected(Job::Plans(records))) => {
                self.shared.lose(count(records.len()));
                self.stopped();
            }
            // Only `Job::Plans` is sent here, so every other job comes back as the one it was.
            Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) => {
                let lost = match job {
                    Job::Plans(plans) => count(plans.len()),
                    Job::SnapshotPrunes(prunes) => count(prunes.len()),
                    Job::PersistJudgements { records, .. } => count(records.len()),
                    Job::PersistUsage { records, .. } => count(records.len()),
                    Job::PersistExits { records, .. } => count(records.len()),
                    Job::Record(_)
                    | Job::Call(_)
                    | Job::RetainCalls(_)
                    | Job::Flush(_)
                    | Job::Retain(_)
                    | Job::Log(_)
                    | Job::PersistLog { .. }
                    | Job::Close => 1,
                };
                self.shared.lose(lost);
            }
        }
    }

    /// Waits until everything handed in before is written or lost.
    pub fn flush(&self) {
        let Some(queue) = &self.queue else {
            return;
        };
        let (answer, answered) = sync_channel(1);
        if queue.send(Job::Flush(FlushAnswer::Blocking(answer))).is_err() {
            // The writer is gone: nothing is left to wait for.
            return;
        }
        // The writer answers when it has written what came before; if it stops first the channel closes and the wait ends.
        if answered.recv().is_err() {
            tracing::debug!("the history writer stopped before it answered a flush");
        }
    }

    /// Waits at most `limit` until everything handed in before is written or lost; a writer that is stuck (a database
    /// another process holds, a queue that is full) is not waited for longer.
    #[must_use]
    pub fn flush_within(&self, limit: Duration) -> Flush {
        let Some(queue) = &self.queue else {
            return Flush::Done;
        };
        let (answer, answered) = sync_channel(1);
        match queue.try_send(Job::Flush(FlushAnswer::Blocking(answer))) {
            Ok(()) => {}
            // The writer is gone: nothing is left to wait for.
            Err(TrySendError::Disconnected(_)) => return Flush::Done,
            // The writer is behind by a whole queue: waiting for it would wait for all of it.
            Err(TrySendError::Full(_)) => return Flush::TimedOut,
        }
        match answered.recv_timeout(limit) {
            // Or the writer stopped before it answered: it has nothing more to write.
            Ok(()) | Err(RecvTimeoutError::Disconnected) => Flush::Done,
            Err(RecvTimeoutError::Timeout) => Flush::TimedOut,
        }
    }

    /// Waits at most `limit`, without blocking a thread of the runtime, until everything handed in before is written or
    /// lost; a writer that is stuck is not waited for longer.
    pub async fn flush_within_async(&self, limit: Duration) -> Flush {
        let Some(queue) = &self.queue else {
            return Flush::Done;
        };
        let (answer, answered) = tokio::sync::oneshot::channel();
        match queue.try_send(Job::Flush(FlushAnswer::Waiting(answer))) {
            Ok(()) => {}
            // The writer is gone: nothing is left to wait for.
            Err(TrySendError::Disconnected(_)) => return Flush::Done,
            // The writer is behind by a whole queue: waiting for it would wait for all of it.
            Err(TrySendError::Full(_)) => return Flush::TimedOut,
        }
        match tokio::time::timeout(limit, answered).await {
            // Or the writer stopped before it answered: it has nothing more to write.
            Ok(Ok(()) | Err(_)) => Flush::Done,
            Err(_) => Flush::TimedOut,
        }
    }

    /// Whether the history is off: nothing is recorded, so nothing is worth working out for it.
    #[must_use]
    pub fn is_disabled(&self) -> bool {
        matches!(*locked(&self.shared.state), HistoryState::Disabled)
    }

    /// Whether the history is being written, and how many records it lost.
    #[must_use]
    pub fn health(&self) -> HistoryHealth {
        HistoryHealth {
            state: locked(&self.shared.state).clone(),
            lost: self.shared.lost.load(Ordering::Relaxed),
        }
    }
}

/// A journal failure must not stop daemon work; report it without exposing payloads.
fn write_call(store: &mut impl Store, record: &super::CallRecord, shared: &Shared) {
    if let Err(error) = store.write_call(record) {
        // SQLite causes can contain rejected values or trigger text; expose only the typed operation summary.
        shared.report_log(Cause::Write(super::WriteKind::Other), || error.to_string());
    }
}

/// Cleanup failures leave subsequent writer jobs available.
fn retain_calls(store: &mut impl Store, before: agent_core::state::Timestamp, shared: &Shared) {
    if let Err(error) = store.retain_calls(before) {
        shared.report(Cause::Retention, || error_chain(&error));
    }
}

/// The body of the writer thread: takes what is queued, a batch at a time, and writes it until it is told to stop or every
/// handle is gone.
fn write_jobs(mut store: impl Store, jobs: &Receiver<Job>, shared: &Shared) {
    let mut closing = false;
    while !closing {
        let Ok(first) = jobs.recv() else {
            return;
        };
        let (mut batch, mut log_batch) = (Vec::new(), Vec::new());
        let mut flushes: Vec<FlushAnswer> = Vec::new();
        let mut next = Some(first);
        while let Some(job) = next.take() {
            match job {
                Job::Call(record) => write_call(&mut store, &record, shared),
                Job::RetainCalls(before) => retain_calls(&mut store, before, shared),
                Job::Record(record) => batch_record(shared, &mut batch, record),
                Job::Log(record) => batch_log(shared, &mut log_batch, record),
                Job::PersistLog { mut record, ack } => {
                    write_batch(&mut store, shared, std::mem::take(&mut batch));
                    write_log_batch(&mut store, shared, std::mem::take(&mut log_batch));
                    let result = if locked(&shared.redactor).log_record(&mut record) {
                        store.write_logs(&[record]).map_err(PersistLogError::Write)
                    } else {
                        Err(PersistLogError::SecretIdentity)
                    };
                    // Cancellation leaves no caller to receive the committed outcome.
                    if ack.send(result).is_err() {
                        tracing::debug!("caller dropped required log persistence receiver");
                    }
                }
                Job::SnapshotPrunes(prunes) => {
                    // A prune marks the row of a snapshot: the records handed in before it go first.
                    write_batch(&mut store, shared, std::mem::take(&mut batch));
                    write_snapshot_prunes(&mut store, shared, &prunes);
                    continue;
                }
                Job::Plans(plans) => {
                    // A plan is kept for a task whose run the history has: the records handed in before it go first.
                    write_batch(&mut store, shared, std::mem::take(&mut batch));
                    write_plans(&mut store, shared, &plans);
                    continue;
                }
                Job::PersistUsage { records, ack } => {
                    write_batch(&mut store, shared, std::mem::take(&mut batch));
                    write_log_batch(&mut store, shared, std::mem::take(&mut log_batch));
                    answer_write(shared, records.len(), store.write_usage(&records), ack);
                    continue;
                }
                Job::PersistExits { records, ack } => {
                    write_batch(&mut store, shared, std::mem::take(&mut batch));
                    write_log_batch(&mut store, shared, std::mem::take(&mut log_batch));
                    answer_write(shared, records.len(), store.write_exits(&records), ack);
                    continue;
                }
                Job::PersistJudgements { records, ack } => {
                    write_batch(&mut store, shared, std::mem::take(&mut batch));
                    write_log_batch(&mut store, shared, std::mem::take(&mut log_batch));
                    let res = store.write_judgements(&records);
                    if let Err(error) = &res {
                        shared.lose(count(records.len()));
                        shared.report(Cause::Write(error.kind()), || error_chain(error));
                    }
                    if ack.send(res).is_err() {
                        tracing::debug!("caller dropped persistence receiver");
                    }
                    continue;
                }
                Job::Retain(request) => {
                    write_batch(&mut store, shared, std::mem::take(&mut batch));
                    write_log_batch(&mut store, shared, std::mem::take(&mut log_batch));
                    if let Err(error) = store.retain(&request) {
                        // History cleanup must not stop active tasks or later writes.
                        shared.report(Cause::Retention, || error_chain(&error));
                    }
                }
                Job::Flush(answer) => flushes.push(answer),
                Job::Close => closing = true,
            }
            if closing || batch.len().saturating_add(log_batch.len()) >= MAX_BATCH {
                break;
            }
            match jobs.try_recv() {
                Ok(job) => next = Some(job),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
            }
        }
        write_batch(&mut store, shared, batch);
        write_log_batch(&mut store, shared, log_batch);
        for answer in flushes {
            // The one who flushes may have given up waiting; there is nobody to tell then.
            if !answer.answer() {
                tracing::debug!("a flush of the history was not waited for");
            }
        }
    }
    count_what_is_left(jobs, shared);
}

/// Counts as lost the records still in the queue when the writer stops, and answers the flushes that wait.
fn count_what_is_left(jobs: &Receiver<Job>, shared: &Shared) {
    while let Ok(job) = jobs.try_recv() {
        match job {
            Job::Call(_) | Job::RetainCalls(_) => shared.report_log(Cause::Unavailable, || {
                "outside call job dropped: writer closed".to_owned()
            }),
            Job::Record(_) => shared.lose(1),
            Job::Flush(answer) => {
                if !answer.answer() {
                    tracing::debug!("a flush of the history was not waited for");
                }
            }
            Job::Retain(_) => shared.report(Cause::Retention, || "writer stopped before retention".to_owned()),
            Job::Plans(plans) => shared.lose(count(plans.len())),
            Job::SnapshotPrunes(prunes) => shared.lose(count(prunes.len())),
            Job::PersistJudgements { records, ack } => {
                shared.lose(count(records.len()));
                drop(ack);
            }
            Job::PersistUsage { records, ack } => {
                shared.lose(count(records.len()));
                drop(ack);
            }
            Job::PersistExits { records, ack } => {
                shared.lose(count(records.len()));
                drop(ack);
            }
            Job::PersistLog { ack, .. } => drop(ack),
            Job::Log(_) | Job::Close => {}
        }
    }
}

/// How many records `len` planned rows are, for the count of what is lost: a count that does not fit `u64` (a 128-bit
/// target) is the largest one there is, so that the loss stays visible.
#[expect(
    clippy::manual_unwrap_or,
    reason = "the fallback is the largest count, not a discarded failure: a usize that does not fit u64 reports every record as lost"
)]
fn count(len: usize) -> u64 {
    match u64::try_from(len) {
        Ok(count) => count,
        Err(_) => u64::MAX,
    }
}

/// Answers a job whose caller does not wait for the commit: a write the database refused loses its `records` and is
/// reported, and the outcome goes to the caller if it still listens.
fn answer_write(
    shared: &Shared,
    records: usize,
    result: Result<(), WriteError>,
    ack: tokio::sync::oneshot::Sender<Result<(), WriteError>>,
) {
    if let Err(error) = &result {
        shared.lose(count(records));
        shared.report(Cause::Write(error.kind()), || error_chain(error));
    }
    if ack.send(result).is_err() {
        tracing::debug!("caller dropped persistence receiver");
    }
}

/// Adds `record` to `batch` unless its identity holds a credential: then it is lost and reported.
fn batch_record(shared: &Shared, batch: &mut Vec<Record>, mut record: Record) {
    if locked(&shared.redactor).record(&mut record) {
        batch.push(record);
    } else {
        shared.lose(1);
        shared.report(Cause::SecretIdentity, || {
            "a record contains a credential in a structured identity".to_owned()
        });
    }
}

/// Adds the daemon log `record` to `batch` unless its identity holds a credential: then it is reported.
fn batch_log(shared: &Shared, batch: &mut Vec<LogRecord>, mut record: LogRecord) {
    if locked(&shared.redactor).log_record(&mut record) {
        batch.push(record);
    } else {
        shared.report_log(Cause::SecretIdentity, || {
            "a daemon log entry contains a credential in a structured identity".to_owned()
        });
    }
}

/// Writes `prunes`; when they cannot be written, each is counted as lost.
fn write_snapshot_prunes(
    store: &mut impl Store,
    shared: &Shared,
    prunes: &[agent_core::snapshot_prune::SnapshotPrune],
) {
    if prunes.is_empty() {
        return;
    }
    if let Err(error) = store.write_snapshot_prunes(prunes) {
        shared.lose(count(prunes.len()));
        shared.report(Cause::Write(error.kind()), || error_chain(&error));
    }
}

/// Writes `plans`; when they cannot be written, each that failed is counted as lost.
fn write_plans(store: &mut impl Store, shared: &Shared, plans: &[super::plans::PlanRecord]) {
    if plans.is_empty() {
        return;
    }
    if let Err(error) = store.write_plans(plans) {
        shared.lose(count(plans.len()));
        shared.report(Cause::Write(error.kind()), || error_chain(&error));
    }
}

/// Writes `batch`; when the batch as a whole is refused, writes its records one by one, so that one that cannot be
/// written loses itself and nothing else.
fn write_batch(store: &mut impl Store, shared: &Shared, batch: Vec<Record>) {
    if batch.is_empty() {
        return;
    }
    let Err(error) = store.write(&batch) else {
        return;
    };
    if batch.len() == 1 {
        shared.lose_to(1, &error);
        return;
    }
    for record in batch {
        if let Err(error) = store.write(std::slice::from_ref(&record)) {
            shared.lose_to(1, &error);
        }
    }
}

/// Writes daemon log `batch`; when the batch as a whole fails, writes its entries one by one and reports failures directly
/// to `stderr` without incrementing [`Shared::lost`].
fn write_log_batch(store: &mut impl Store, shared: &Shared, batch: Vec<LogRecord>) {
    if batch.is_empty() {
        return;
    }
    let Err(error) = store.write_logs(&batch) else {
        return;
    };
    if batch.len() == 1 {
        shared.report_log(Cause::Write(error.kind()), || error_chain(&error));
        return;
    }
    for record in batch {
        if let Err(error) = store.write_logs(std::slice::from_ref(&record)) {
            shared.report_log(Cause::Write(error.kind()), || error_chain(&error));
        }
    }
}
