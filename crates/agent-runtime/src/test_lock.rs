//! The machine's test lock as the daemon reads it: the wait mark `tools/test-lock.sh` writes while a command waits
//! in line for the lock, and the timeout that does not count that wait.

use std::path::Path;
use std::time::Duration;

use crate::text_file::read_text_file;

/// The variable that makes `tools/test-lock.sh` wait in line for the machine's test lock instead of refusing at once:
/// a gate the daemon runs waits for another test run to end rather than fail for it.
pub const TEST_LOCK_WAIT_VARIABLE: &str = "TEST_LOCK_WAIT";

/// The variable that names the file `tools/test-lock.sh` marks its wait in, so the daemon can pause the gate's timeout
/// while it waits for the machine test lock.
pub const TEST_LOCK_MARK_VARIABLE: &str = "TEST_LOCK_MARK";

/// The variable that gives the gate command its priority in the machine's test-lock line (`merge`, `member`, or unset),
/// so that the lock goes to the most urgent waiter first.
pub const TEST_LOCK_PRIORITY_VARIABLE: &str = "TEST_LOCK_PRIORITY";

/// Maximum bytes read from a gate command's wait mark (`waiting <unix>` or `held <unix>`).
pub const TEST_LOCK_MARK_MAX_BYTES: usize = 64;

/// What ended the wait for a command before it finished.
#[derive(Debug, PartialEq, Eq)]
pub enum Expired {
    /// The command ran over its timeout, the time it spent waiting for the machine test lock not counted.
    Timeout,
    /// The command waited for the machine test lock in one stretch longer than the limit.
    LockWait {
        /// How long it waited in that one stretch, for the log.
        waited: Duration,
    },
}

/// State observed in a gate command's machine test-lock wait mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitMark {
    /// The command is waiting in line for the lock.
    Waiting,
    /// The command holds the lock; `changed_at` is when the mark switched to `held`, if known.
    Held {
        /// Modification time or timestamp of the `held` mark, if available.
        changed_at: Option<std::time::SystemTime>,
    },
    /// No readable, within-bound wait mark, or content that is neither `waiting` nor `held`.
    Inactive,
}

/// Tracks active vs. lock-wait time across ticks of a gate command's timeout watch.
#[derive(Debug)]
pub struct TimeoutTracker {
    /// When the command started.
    started: std::time::Instant,
    /// Timestamp of the previous tick (or `started` before the first tick).
    last_tick: std::time::Instant,
    /// Total time spent waiting for the machine test lock (excluded from `timeout`).
    paused: Duration,
    /// Duration of the current uninterrupted stretch spent waiting for the lock.
    wait_streak: Duration,
    /// Whether the previous tick observed [`WaitMark::Waiting`].
    was_waiting: bool,
    /// Active-time limit for the command.
    timeout: Duration,
    /// Maximum duration allowed for one uninterrupted wait stretch.
    lock_wait_limit: Duration,
}

impl TimeoutTracker {
    /// Starts tracking a command launched at `started` with `timeout` and `lock_wait_limit`.
    #[must_use]
    pub const fn new(started: std::time::Instant, timeout: Duration, lock_wait_limit: Duration) -> Self {
        Self {
            started,
            last_tick: started,
            paused: Duration::ZERO,
            wait_streak: Duration::ZERO,
            was_waiting: false,
            timeout,
            lock_wait_limit,
        }
    }

    /// Advances the tracker to `now` (wall clock `now_wall`) after observing `mark`.
    pub fn advance(
        &mut self,
        now: std::time::Instant,
        now_wall: std::time::SystemTime,
        mark: WaitMark,
    ) -> Option<Expired> {
        let tick = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;
        match mark {
            WaitMark::Waiting => {
                self.paused = self.paused.saturating_add(tick);
                self.wait_streak = self.wait_streak.saturating_add(tick);
                self.was_waiting = true;
                if self.wait_streak > self.lock_wait_limit {
                    return Some(Expired::LockWait {
                        waited: self.wait_streak,
                    });
                }
            }
            WaitMark::Held { changed_at } => {
                if self.was_waiting {
                    // Credit the portion of this tick spent waiting before the mark switched to `held`.
                    let waiting_part = changed_at.map_or(Duration::ZERO, |at| {
                        let held_for = now_wall.duration_since(at).unwrap_or(Duration::ZERO);
                        tick.saturating_sub(held_for)
                    });
                    self.paused = self.paused.saturating_add(waiting_part);
                    self.was_waiting = false;
                }
                self.wait_streak = Duration::ZERO;
            }
            WaitMark::Inactive => {
                self.was_waiting = false;
                self.wait_streak = Duration::ZERO;
            }
        }
        let active = now.saturating_duration_since(self.started).saturating_sub(self.paused);
        (active >= self.timeout).then_some(Expired::Timeout)
    }
}

/// Reads the wait mark at `mark` with a strict byte bound ([`TEST_LOCK_MARK_MAX_BYTES`]): a missing, unreadable, or
/// oversized mark counts as [`WaitMark::Inactive`] (old commits without the marker keep existing timeout behaviour,
/// and an untrusted gate cannot grow daemon memory).
pub async fn read_wait_mark(mark: &Path) -> WaitMark {
    let Ok(Some(file)) = read_text_file(mark, TEST_LOCK_MARK_MAX_BYTES).await else {
        return WaitMark::Inactive;
    };
    if file.text.starts_with("waiting") {
        WaitMark::Waiting
    } else if let Some(rest) = file.text.strip_prefix("held") {
        let changed_at = tokio::fs::metadata(mark)
            .await
            .ok()
            .and_then(|meta| meta.modified().ok())
            .or_else(|| parse_mark_timestamp(rest));
        WaitMark::Held { changed_at }
    } else {
        WaitMark::Inactive
    }
}

/// Parses the optional Unix-seconds timestamp after `held` in a wait mark.
fn parse_mark_timestamp(rest: &str) -> Option<std::time::SystemTime> {
    let seconds: u64 = rest.trim().parse().ok()?;
    std::time::SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests;
