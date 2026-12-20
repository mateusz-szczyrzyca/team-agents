//! Stops a worker's run that lasts past `[workers] seconds` while it runs, in the team look.

use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::state::{StopCause, Timestamp};
use agent_runtime::process::error_chain;

use super::Owner;

impl Owner {
    /// Stops the worker runs of `team` that have lasted at least `[workers] seconds`; a limit of `0` stops nothing.
    pub(super) fn cut_overdue_workers(&mut self, team: &TeamId) {
        // The bound belongs to the repository the team works on: its rules file holds its own limit.
        let limit = self.worker_settings_of(team).seconds();
        if limit == 0 {
            return;
        }
        let now = match Timestamp::now(&self.parts.clock) {
            Ok(now) => now,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    operation = "worker_seconds",
                    error = %error_chain(&error),
                    "the clock gives no time: worker runs were not timed"
                );
                return;
            }
        };
        let overdue: Vec<TaskId> = self
            .serving
            .iter()
            .filter(|(task, served)| {
                !self.stop_causes.contains_key(*task)
                    && self.cancels.contains_key(*task)
                    && self
                        .parts
                        .state
                        .find_task(&served.requester_task)
                        .is_some_and(|found| found.team.id() == team)
                    && elapsed_seconds(now, served.started).is_some_and(|seconds| seconds >= limit)
            })
            .map(|(task, _)| task.clone())
            .collect();
        for task in overdue {
            self.stop_causes.insert(task.clone(), StopCause::WorkerSeconds);
            if let Some(cancel) = self.cancels.get(&task) {
                cancel.cancel();
            }
        }
    }
}

/// The whole seconds between `started` and `now`, or `None` when the clock is behind `started`.
fn elapsed_seconds(now: Timestamp, started: Timestamp) -> Option<u64> {
    let whole = (now.as_utc() - started.as_utc()).whole_seconds();
    if whole < 0 {
        return None;
    }
    u64::try_from(whole).ok()
}
