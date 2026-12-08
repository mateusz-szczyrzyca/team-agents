//! The order of the tasks in the team tables: a running task first, newest start first, then the tasks that ran,
//! by when their last run ended, newest first, then the tasks that never ran, in the order they were given.

#[cfg(test)]
mod tests;

use std::cmp::Reverse;

use agent_core::state::{Run, RunState, Timestamp};
use agent_core::status::TaskStatus;

/// When one run of a task started and, once it is over, when it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunTimes {
    /// When the CLI of the run was started.
    pub(crate) started: Timestamp,
    /// When the run ended; `None` while it goes on.
    pub(crate) ended: Option<Timestamp>,
}

/// The sort key of a task: a smaller key is listed first. Its variants are declared in the order of the groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TaskOrder {
    /// A running task, keyed by the start of its newest run; `None` (no run known) sorts last in the group.
    Running(Reverse<Option<Timestamp>>),
    /// A task that ran and is not running, keyed by the end of its newest ended run.
    Ended(Reverse<Timestamp>),
    /// A task with no ended run and no running status: it keeps the order it was given.
    Never,
}

impl RunTimes {
    /// The times of the member's `runs`, in the order the member keeps them.
    pub(crate) fn of_runs(runs: &[Run]) -> Vec<Self> {
        runs.iter()
            .map(|run| Self {
                started: run.started_at(),
                ended: match run.state() {
                    RunState::Running => None,
                    RunState::Ended { at, .. } => Some(*at),
                },
            })
            .collect()
    }
}

/// The sort key of a task with `status` and its `runs`, oldest first.
pub(crate) fn task_order(status: TaskStatus, runs: &[RunTimes]) -> TaskOrder {
    if status == TaskStatus::Running {
        return TaskOrder::Running(Reverse(runs.iter().map(|run| run.started).max()));
    }
    match runs.iter().filter_map(|run| run.ended).max() {
        Some(ended) => TaskOrder::Ended(Reverse(ended)),
        None => TaskOrder::Never,
    }
}
