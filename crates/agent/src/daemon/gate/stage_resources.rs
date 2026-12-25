//! Ordered acquisition and RAII release of shared `[resources.NAME]` locks for stage checks.

use std::{sync::Arc, time::Duration};

use agent_core::config::CheckName;
use agent_core::decide::resources::{Acquisition, Caller, Limits, Use};
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::state::{InvalidTimestamp, Timestamp};
use agent_runtime::clock::SharedClock;
use tokio_util::sync::CancellationToken;

use crate::daemon::resource_run::{LockGuard, leave_or_release_for};
use crate::daemon::resources::Board;

/// Poll interval while waiting in line for a held device lock.
const POLL: Duration = Duration::from_millis(50);

/// Result of attempting to acquire all resources declared in a stage check's `needs`.
pub(super) enum AcquireOutcome {
    /// Every required resource lock was acquired; carries the guards and the shortest `hold` limit (if any).
    Acquired(Vec<LockGuard>, Option<Duration>),
    /// Waiting for `resource` exceeded its `wait_minutes` limit.
    TimedOut(CheckName, u64),
    /// A resource was unusable, undeclared, or already held/waited by the same task.
    Refused(String),
    /// The stage job was cancelled while waiting for a resource.
    Cancelled,
}

/// Acquires the locks of `needs` in ascending resource-name order before a stage check runs.
pub(super) async fn acquire_in_order(
    board: &Arc<Board>,
    clock: &SharedClock,
    task: &TaskId,
    check: &CheckName,
    needs: &[CheckName],
    cancel: &CancellationToken,
) -> Result<AcquireOutcome, InvalidTimestamp> {
    if needs.is_empty() {
        return Ok(AcquireOutcome::Acquired(Vec::new(), None));
    }
    let mut ordered = needs.to_vec();
    ordered.sort();
    ordered.dedup();
    let mut guards = Vec::with_capacity(ordered.len());
    let mut min_hold: Option<Duration> = None;
    for name in ordered {
        if cancel.is_cancelled() {
            return Ok(AcquireOutcome::Cancelled);
        }
        let at = Timestamp::now(clock)?;
        let caller = Caller {
            task: task.clone(),
            what: Use::StageCheck(check.clone()),
            at,
        };
        let acq = match board.acquire(&name, caller.clone()) {
            Ok(acq) => acq,
            Err(err) => return Ok(AcquireOutcome::Refused(err.to_string())),
        };
        let Some(limits) = board.limits(&name) else {
            return Ok(AcquireOutcome::Refused(format!(
                "declared resource {name} has no limits"
            )));
        };
        match acq {
            Acquisition::AlreadyHolds | Acquisition::AlreadyWaits => {
                let msg = format!("task {task} already holds or waits for resource {name}");
                return Ok(AcquireOutcome::Refused(msg));
            }
            Acquisition::Holds => {}
            Acquisition::Waits { .. } => {
                if let Some(early) = wait_in_line(board, clock, &name, &caller, limits, cancel).await {
                    return Ok(early);
                }
            }
        }
        min_hold = Some(min_hold.map_or(limits.hold(), |prev| prev.min(limits.hold())));
        tracing::info!(
            event = LogEvent::ResourceAcquired.as_str(), resource = name.as_str(), task = %task,
            check = check.as_str(), "acquired shared resource lock for stage check"
        );
        guards.push(LockGuard {
            board: Arc::clone(board),
            clock: clock.clone(),
            name,
            task: task.clone(),
            fallback_at: at,
        });
    }
    Ok(AcquireOutcome::Acquired(guards, min_hold))
}

/// Polls `board` until `caller` holds `name` (`None`), or returns an early [`AcquireOutcome`].
async fn wait_in_line(
    board: &Board,
    clock: &SharedClock,
    name: &CheckName,
    caller: &Caller,
    limits: Limits,
    cancel: &CancellationToken,
) -> Option<AcquireOutcome> {
    let started = tokio::time::Instant::now();
    loop {
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = cancel.cancelled() => {
                leave_or_release_for(board, clock, name, &caller.task, caller.at);
                return Some(AcquireOutcome::Cancelled);
            }
        }
        match board.acquire(name, caller.clone()) {
            Ok(Acquisition::Holds | Acquisition::AlreadyHolds) => return None,
            Ok(Acquisition::Waits { .. } | Acquisition::AlreadyWaits) if started.elapsed() >= limits.wait() => {
                leave_or_release_for(board, clock, name, &caller.task, caller.at);
                let wait_minutes = limits.wait().as_secs() / 60;
                tracing::warn!(
                    event = LogEvent::ResourceWaitRefused.as_str(), resource = name.as_str(),
                    task = %caller.task, wait_minutes, "refused shared resource wait after limit elapsed"
                );
                return Some(AcquireOutcome::TimedOut(name.clone(), wait_minutes));
            }
            Ok(Acquisition::Waits { .. } | Acquisition::AlreadyWaits) => {}
            Err(err) => return Some(AcquireOutcome::Refused(err.to_string())),
        }
    }
}
