//! Answers `Command::History` from the history file on the connection's task, outside the owner loop.
use agent_core::ids::RunId;
use agent_core::protocol::FailureKind::{Internal, Invalid, Refused};
use agent_core::protocol::HistoryWindow::{After, Before, Newest};
use agent_core::protocol::{
    Coverage, Failure, FailureKind, HistoryEnd, HistoryQuery, HistoryRequest, HistoryRun, HistoryUsage, HistoryWindow,
    Reply,
};
use agent_runtime::history::{LogFilter, LogWindow, ReadError, Reader, RunRow};
use agent_runtime::process::error_chain;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::{collections::BTreeMap, num::NonZeroUsize, path::Path, time::Duration};
use tokio::sync::Semaphore;
type Res<T = ()> = Result<T, Failure>;
/// The most rows one history answer returns.
pub(super) const MAX_HISTORY_ROWS: u32 = 1000;
/// The most steps one history answer returns.
const MAX_HISTORY_STEPS: usize = 256;
/// The most covered runs one history page loads.
const MAX_HISTORY_RUNS: NonZeroUsize = NonZeroUsize::new(64).unwrap();
/// The history reads that may run at once on the blocking pool.
const MAX_HISTORY_WORK: usize = 4;
/// The most bytes one history answer may encode to.
pub(super) const MAX_HISTORY_ANSWER_BYTES: usize = 4 << 20;
/// The bytes kept free for the continuation and the closing punctuation.
pub(super) const CONTINUATION_BYTES: usize = 64;
/// The most bytes one run's usage entry and its separator take in a history answer.
const USAGE_RESERVE_BYTES: usize = 256;
/// The bounded pool of history reads shared by every connection.
#[derive(Clone)]
pub(super) struct HistoryWork {
    /// The permits of the blocking reads.
    permits: Arc<Semaphore>,
    /// How long one read may run before it is cancelled.
    budget: Duration,
    /// How long a request waits for a permit before it is refused.
    admission: Duration,
}
impl HistoryWork {
    pub(super) fn shared() -> Self {
        Self::new(MAX_HISTORY_WORK, Duration::from_secs(30), Duration::from_secs(2))
    }
    fn new(permits: usize, budget: Duration, admission: Duration) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(permits)),
            budget,
            admission,
        }
    }
    /// Runs `job` on a blocking thread with its permit held until the closure ends; dropping the caller cancels it.
    pub(super) async fn run<T: Send + 'static>(&self, job: impl FnOnce(&Cancel) -> Res<T> + Send + 'static) -> Res<T> {
        let acquire = tokio::time::timeout(self.admission, Arc::clone(&self.permits).acquire_owned());
        let Ok(Ok(permit)) = acquire.await else {
            return Err(failure(Refused, "too many history reads; try again"));
        };
        let token = Cancel::default();
        let job_token = token.clone();
        let mut handle = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            job(&job_token)
        });
        tokio::select! {
            joined = &mut handle => joined.map_err(|e| failure(Internal, format!("history read failed: {e}")))?,
            () = tokio::time::sleep(self.budget) => Err(failure(Refused, "history read timed out")),
        }
    }
}
/// Stops the database query a history read is running.
type Interrupt = Box<dyn Fn() + Send + Sync>;
/// A history read's cancellation handle; dropping a handle cancels the read.
#[derive(Clone, Default)]
pub(super) struct Cancel(Arc<(AtomicBool, Mutex<Option<Interrupt>>)>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.cancel();
    }
}
impl Cancel {
    fn cancel(&self) {
        self.0.0.store(true, Ordering::SeqCst);
        if let Some(interrupt) = self.0.1.lock().unwrap_or_else(PoisonError::into_inner).take() {
            interrupt();
        }
    }
    fn is_cancelled(&self) -> bool {
        self.0.0.load(Ordering::SeqCst)
    }
    pub(super) fn attach(&self, interrupt: impl Fn() + Send + Sync + 'static) {
        *self.0.1.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(interrupt));
        if self.is_cancelled() {
            self.cancel();
        }
    }
    pub(super) fn check(&self) -> Res {
        (!self.is_cancelled())
            .then_some(())
            .ok_or_else(|| failure(Refused, "history read cancelled"))
    }
    /// A closure that reports whether this read is cancelled, without cancelling it when dropped.
    pub(super) fn probe(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let state = Arc::clone(&self.0);
        move || state.0.load(Ordering::SeqCst)
    }
}
/// The UTF-8 byte length of the JSON text `encode` writes.
fn encoded_len(encode: impl FnOnce() -> Result<String, serde_json::Error>) -> Res<usize> {
    Ok(encode().map_err(|error| failure(Internal, error.to_string()))?.len())
}
/// Whether `len` bytes and the separator of another member fit the answer budget with `count` members already used.
fn fits(used: usize, count: usize, len: usize) -> bool {
    used.saturating_add(len).saturating_add(usize::from(count > 0)) <= MAX_HISTORY_ANSWER_BYTES - CONTINUATION_BYTES
}
/// Adds `len` bytes and the separator of a JSON member to `used`, refusing a value past the answer budget.
fn add(used: &mut usize, count: usize, len: usize) -> Res {
    if !fits(*used, count, len) {
        return Err(failure(Invalid, "answer exceeds the 4 MiB budget"));
    }
    *used = used.saturating_add(len).saturating_add(usize::from(count > 0));
    Ok(())
}
/// Adds `found` and reserves its usage entry in `used`; returns whether the run fits the budget.
fn add_run(map: &mut BTreeMap<RunId, HistoryRun>, used: &mut usize, found: RunRow, covered: Coverage) -> Res<bool> {
    let (start, ended) = (found.start.value, HistoryEnd::from(found.end.is_some()));
    let run = HistoryRun { start, covered, ended };
    let len = encoded_len(|| serde_json::to_string(&run))? + USAGE_RESERVE_BYTES;
    if !fits(*used, map.len(), len) {
        return Ok(false);
    }
    add(used, map.len(), len)?;
    map.insert(run.start.run.clone(), run);
    Ok(true)
}
/// Answers one history query read-only from `path`, within the work, row, step and byte bounds.
pub(super) async fn answer(work: &HistoryWork, path: Option<&Path>, request: HistoryRequest) -> Res<Reply> {
    let path = path.ok_or_else(|| failure(Internal, "no history"))?.to_path_buf();
    let query = request.query;
    let limit = match query.window {
        Newest { limit } | After { limit, .. } | Before { limit, .. } => limit,
    };
    if limit > MAX_HISTORY_ROWS {
        let message = format!("limit {limit} exceeds {MAX_HISTORY_ROWS} rows a page");
        return Err(failure(Invalid, message));
    }
    work.run(move |cancel| read_reply(&path, &query, cancel)).await
}
fn read_reply(path: &Path, query: &HistoryQuery, cancel: &Cancel) -> Res<Reply> {
    let window = match query.window {
        HistoryWindow::Newest { limit } => LogWindow::Newest(limit),
        HistoryWindow::After { id, limit } => LogWindow::After { id, limit },
        HistoryWindow::Before { id, limit } => LogWindow::Before { id, limit },
    };
    let filter = LogFilter::from(query);
    cancel.check()?;
    let reader = Reader::open(path).map_err(|error| read_failure(&error))?;
    cancel.attach(reader.interrupt_handle());
    cancel.check()?;
    let rows = reader.log_rows(&filter, window).map_err(|error| read_failure(&error))?;
    let out_rows: Vec<_> = rows.iter().map(agent_core::log::HistoryRow::from).collect();
    let (mut runs, mut usage, mut steps) = (BTreeMap::new(), BTreeMap::new(), Vec::new());
    let (mut continuation, mut used) = (None, 128);
    for (count, row) in out_rows.iter().enumerate() {
        add(&mut used, count, encoded_len(|| serde_json::to_string(row))?)?;
    }
    let rows_only = filter.level.is_some() || filter.event.is_some() || filter.supervisor.is_some();
    if let Some(cursors) = query.steps.as_ref().filter(|_| !rows_only) {
        let budget = (MAX_HISTORY_ANSWER_BYTES - CONTINUATION_BYTES - 65_536).saturating_sub(used);
        let (page, next) = reader
            .covered_page(&filter, query.after.as_ref(), MAX_HISTORY_RUNS, budget)
            .map_err(|error| read_failure(&error))?;
        'runs: for found in page {
            cancel.check()?;
            let run = found.start.value.run.clone();
            if steps.len() >= MAX_HISTORY_STEPS || !add_run(&mut runs, &mut used, found, Coverage::Covered)? {
                continuation = Some(run);
                break;
            }
            let mut after = cursors.get(&run).copied().unwrap_or(0);
            while let Some(stored) = reader.step_after(&run, after).map_err(|error| read_failure(&error))? {
                cancel.check()?;
                let step = stored.value;
                if steps.len() == MAX_HISTORY_STEPS {
                    continuation = Some(run);
                    break 'runs;
                }
                let len = encoded_len(|| serde_json::to_string(&step))?;
                if !steps.is_empty() && !fits(used, steps.len(), len) {
                    continuation = Some(run);
                    break 'runs;
                }
                add(&mut used, steps.len(), len)?;
                after = step.number.get();
                steps.push(step);
            }
        }
        continuation = continuation.or(next);
    }
    let resume = query.steps.is_none().then_some(query.after.as_ref()).flatten();
    let row_runs: BTreeSet<_> = rows.iter().filter_map(|row| row.run()).collect();
    for run in row_runs
        .into_iter()
        .skip_while(|run| resume.is_some_and(|after| *run < after))
    {
        cancel.check()?;
        if !runs.contains_key(run) {
            let estimated = reader.run_metadata_size(run).map_err(|error| read_failure(&error))?;
            if estimated.is_some_and(|size| !fits(used, runs.len(), size + USAGE_RESERVE_BYTES)) {
                continuation.get_or_insert_with(|| run.clone());
                break;
            }
            if let Some(found) = reader.run(run).map_err(|error| read_failure(&error))?
                && !add_run(&mut runs, &mut used, found, Coverage::RowOnly)?
            {
                continuation.get_or_insert_with(|| run.clone());
                break;
            }
        }
    }
    let ids: Vec<RunId> = runs.keys().cloned().collect();
    for (run, value) in reader.run_usages(&ids).map_err(|error| read_failure(&error))? {
        cancel.check()?;
        usage.insert(run, HistoryUsage::from(value));
    }
    Ok(Reply::History {
        rows: out_rows,
        runs: runs.into_values().collect(),
        steps,
        usage,
        continuation,
    })
}
/// A failure of a history read or answer with `kind` and `message`.
fn failure(kind: FailureKind, message: impl Into<String>) -> Failure {
    let message = message.into();
    Failure { kind, message }
}
fn read_failure(error: &ReadError) -> Failure {
    failure(Internal, error_chain(error))
}
#[cfg(test)]
mod tests;
