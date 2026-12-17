//! How much of a round's coding run time its workers did, for `agent status`.

use crate::kinds::Role;
use crate::state::Timestamp;

/// One run of a round as far as its time goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSpan {
    /// Role the run was started with; decides whether it counts as coding time.
    pub role: Role,
    /// When the run started.
    pub start: Timestamp,
    /// When the run ended; `None` while it is still going, counted up to `now`.
    pub end: Option<Timestamp>,
}

/// The coding run time of a round and the part of it that workers did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerTime {
    /// Seconds of the runs of workers; never more than `coding_seconds`.
    pub worker_seconds: u64,
    /// Seconds of all coding runs, workers included.
    pub coding_seconds: u64,
}

impl WorkerTime {
    /// The text `agent status` adds to a round's line, or `None` when the round has no coding run time.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        if self.coding_seconds == 0 {
            return None;
        }
        let percent = self.worker_seconds.saturating_mul(100) / self.coding_seconds;
        Some(format!(
            "workers {}m of {}m ({percent}%)",
            self.worker_seconds / 60,
            self.coding_seconds / 60
        ))
    }
}

/// The worker time of a round from its runs, measured at `now` for the runs still going.
///
/// Only the coding roles count: solo tasks, coordinators, members and workers. A run that ends before
/// it starts counts as zero seconds instead of a negative length.
#[must_use]
pub fn worker_time(runs: &[RunSpan], now: Timestamp) -> WorkerTime {
    let mut time = WorkerTime {
        worker_seconds: 0,
        coding_seconds: 0,
    };
    for run in runs {
        if !is_coding(run.role) {
            continue;
        }
        let seconds = seconds_of(run, now);
        time.coding_seconds = time.coding_seconds.saturating_add(seconds);
        if run.role == Role::Worker {
            time.worker_seconds = time.worker_seconds.saturating_add(seconds);
        }
    }
    time
}

/// Whether a run with `role` is coding time of its round.
fn is_coding(role: Role) -> bool {
    matches!(role, Role::Solo | Role::Coordinator | Role::Member | Role::Worker)
}

/// Seconds a run took, or takes so far; zero when it ends before it starts.
fn seconds_of(run: &RunSpan, now: Timestamp) -> u64 {
    let end = run.end.unwrap_or(now);
    let length = (end.as_utc() - run.start.as_utc()).whole_seconds();
    u64::try_from(length).unwrap_or(0)
}

#[cfg(test)]
mod tests;
