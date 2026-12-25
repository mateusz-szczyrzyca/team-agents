//! Ordered acquisition and RAII release of shared `[resources.NAME]` locks for stage checks.

use std::sync::Arc;
use std::time::Duration;

use agent_core::config::CheckName;
use agent_core::decide::resources::{Acquisition, Caller, Limits, Release, Use};
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::state::{InvalidTimestamp, Timestamp};
use agent_runtime::clock::SharedClock;
use tokio_util::sync::CancellationToken;

use crate::daemon::resources::Board;

/// Poll interval while waiting in line for a held device lock.
const POLL: Duration = Duration::from_millis(50);

/// Whether releasing a resource lock should emit [`LogEvent::ResourceReleased`].
#[derive(Clone, Copy)]
enum LogRelease {
    /// Emit `resource_released` (used after `resource_acquired` was emitted).
    Emit,
    /// Release silently (used when a waiter was promoted between polls before `resource_acquired`).
    Silent,
}

/// Releases one resource lock and logs [`LogEvent::ResourceReleased`] when dropped.
pub(super) struct StageLockGuard {
    /// Shared device lock board.
    board: Arc<Board>,
    /// Daemon clock used to compute the held duration.
    clock: SharedClock,
    /// Held resource name.
    name: CheckName,
    /// Task holding the resource.
    task: TaskId,
    /// Acquisition timestamp used as fallback if the clock fails on release.
    fallback_at: Timestamp,
}

impl Drop for StageLockGuard {
    fn drop(&mut self) {
        release_lock(
            &self.board,
            &self.clock,
            &self.name,
            &self.task,
            self.fallback_at,
            LogRelease::Emit,
        );
    }
}

/// Result of attempting to acquire all resources declared in a stage check's `needs`.
pub(super) enum AcquireOutcome {
    /// Every required resource lock was acquired and is held by the returned guards.
    Acquired(Vec<StageLockGuard>),
    /// Waiting for `resource` exceeded its `wait_minutes` limit.
    TimedOut {
        /// The resource whose wait limit elapsed.
        resource: CheckName,
        /// The resource's configured wait limit in whole minutes.
        wait_minutes: u64,
    },
    /// A resource was unusable, undeclared, or already held/waited by the same task.
    Refused {
        /// Human-readable reason written to the stage check log.
        reason: String,
    },
    /// The stage job was cancelled while waiting for a resource.
    Cancelled,
}

/// Acquires the locks of `needs` in ascending resource-name order before a stage check runs.
///
/// Any locks acquired before a timeout, refusal, or cancellation are released automatically when the partial guard list
/// is dropped.
pub(super) async fn acquire_in_order(
    board: &Arc<Board>,
    clock: &SharedClock,
    task: &TaskId,
    check: &CheckName,
    needs: &[CheckName],
    cancel: &CancellationToken,
) -> Result<AcquireOutcome, InvalidTimestamp> {
    if needs.is_empty() {
        return Ok(AcquireOutcome::Acquired(Vec::new()));
    }
    let mut ordered = needs.to_vec();
    ordered.sort();
    ordered.dedup();
    let mut guards = Vec::with_capacity(ordered.len());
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
        let acquisition = match board.acquire(&name, caller.clone()) {
            Ok(acquisition) => acquisition,
            Err(refusal) => {
                return Ok(AcquireOutcome::Refused {
                    reason: refusal.to_string(),
                });
            }
        };
        let Some(limits) = board.limits(&name) else {
            return Ok(AcquireOutcome::Refused {
                reason: format!("declared resource {name} has no limits"),
            });
        };
        match acquisition {
            Acquisition::AlreadyHolds => {
                return Ok(AcquireOutcome::Refused {
                    reason: format!("task {task} already holds resource {name}"),
                });
            }
            Acquisition::AlreadyWaits => {
                return Ok(AcquireOutcome::Refused {
                    reason: format!("task {task} is already waiting for resource {name}"),
                });
            }
            Acquisition::Holds => {}
            Acquisition::Waits { .. } => match wait_in_line(board, clock, &name, &caller, limits, cancel).await {
                WaitResult::Acquired => {}
                WaitResult::TimedOut { wait_minutes } => {
                    return Ok(AcquireOutcome::TimedOut {
                        resource: name,
                        wait_minutes,
                    });
                }
                WaitResult::Refused { reason } => {
                    return Ok(AcquireOutcome::Refused { reason });
                }
                WaitResult::Cancelled => return Ok(AcquireOutcome::Cancelled),
            },
        }
        tracing::info!(
            event = LogEvent::ResourceAcquired.as_str(),
            resource = name.as_str(),
            task = %task,
            check = check.as_str(),
            "acquired shared resource lock for stage check"
        );
        guards.push(StageLockGuard {
            board: Arc::clone(board),
            clock: clock.clone(),
            name,
            task: task.clone(),
            fallback_at: at,
        });
    }
    Ok(AcquireOutcome::Acquired(guards))
}

/// Outcome of waiting in line for one resource lock.
enum WaitResult {
    /// The caller was promoted to holder.
    Acquired,
    /// The wait limit elapsed before promotion.
    TimedOut {
        /// Configured wait limit in whole minutes.
        wait_minutes: u64,
    },
    /// The resource became unusable or undeclared while waiting.
    Refused {
        /// Human-readable refusal reason.
        reason: String,
    },
    /// The stage job was cancelled while waiting.
    Cancelled,
}

/// Polls `board` until `caller` holds `name`, `limits.wait()` elapses, or `cancel` fires.
async fn wait_in_line(
    board: &Board,
    clock: &SharedClock,
    name: &CheckName,
    caller: &Caller,
    limits: Limits,
    cancel: &CancellationToken,
) -> WaitResult {
    let started = tokio::time::Instant::now();
    loop {
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = cancel.cancelled() => {
                leave_or_release(board, clock, name, &caller.task, caller.at);
                return WaitResult::Cancelled;
            }
        }
        match board.acquire(name, caller.clone()) {
            Ok(Acquisition::Holds | Acquisition::AlreadyHolds) => return WaitResult::Acquired,
            Ok(Acquisition::Waits { .. } | Acquisition::AlreadyWaits) => {
                if started.elapsed() >= limits.wait() {
                    leave_or_release(board, clock, name, &caller.task, caller.at);
                    let wait_minutes = limits.wait().as_secs() / 60;
                    tracing::warn!(
                        event = LogEvent::ResourceWaitRefused.as_str(),
                        resource = name.as_str(),
                        task = %caller.task,
                        wait_minutes,
                        "refused shared resource wait after limit elapsed"
                    );
                    return WaitResult::TimedOut { wait_minutes };
                }
            }
            Err(refusal) => {
                return WaitResult::Refused {
                    reason: refusal.to_string(),
                };
            }
        }
    }
}

/// Removes `task` from `name`'s wait queue, or releases the lock silently if promoted between polls.
fn leave_or_release(board: &Board, clock: &SharedClock, name: &CheckName, task: &TaskId, fallback_at: Timestamp) {
    match board.leave(name, task) {
        Ok(true) => {}
        Ok(false) => release_lock(board, clock, name, task, fallback_at, LogRelease::Silent),
        Err(error) => tracing::warn!(task = %task, resource = name.as_str(), %error, "failed to leave resource queue"),
    }
}

/// Releases `name` held by `task` and emits [`LogEvent::ResourceReleased`] when `log` is [`LogRelease::Emit`].
fn release_lock(
    board: &Board,
    clock: &SharedClock,
    name: &CheckName,
    task: &TaskId,
    fallback_at: Timestamp,
    log: LogRelease,
) {
    let at = Timestamp::now(clock).unwrap_or_else(|error| {
        // Releasing the lock must still proceed if the clock fails.
        tracing::warn!(task = %task, %error, "clock failed while releasing resource lock");
        fallback_at
    });
    match board.release(name, task, at) {
        Ok(Release::Released { held_for, .. }) => {
            if matches!(log, LogRelease::Emit) {
                tracing::info!(
                    event = LogEvent::ResourceReleased.as_str(),
                    resource = name.as_str(),
                    task = %task,
                    held_seconds = held_for.as_secs(),
                    "released shared resource lock for stage check"
                );
            }
        }
        Ok(Release::NotHeld) => {}
        Err(error) => {
            tracing::warn!(task = %task, resource = name.as_str(), %error, "failed to release resource lock");
        }
    }
}
