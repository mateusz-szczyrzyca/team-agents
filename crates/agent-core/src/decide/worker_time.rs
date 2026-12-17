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
    pub fn text(&self) -> Option<String> {
        Some(String::new())
    }
}

/// The worker time of a round from its runs, measured at `now` for the runs still going.
///
/// Only the coding roles count: solo tasks, coordinators, members and workers. A run that ends before
/// it starts counts as zero seconds instead of a negative length.
pub fn worker_time(_runs: &[RunSpan], _now: Timestamp) -> WorkerTime {
    WorkerTime {
        worker_seconds: 0,
        coding_seconds: 1,
    }
}

#[cfg(test)]
mod tests;
