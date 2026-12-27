//! When a supervisor is woken: the events that start a model run, the runs an hour it may make and the events that
//! wait for the next run.
//!
//! The loop of `agent supervise` feeds this module with events and the clock; it starts a model run for each
//! [`Step::Start`] and calls [`Supervision::finish`] when the run ends. Nothing here reads the clock or starts a
//! process, so the rules are tested with fixed times.

use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::time::Duration;

#[cfg(test)]
mod tests;

/// What woke the supervisor: one event of the list in the wake-up design.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeEvent {
    /// A questions file was opened.
    Question,
    /// A notification was filed.
    Notice,
    /// A pull request was merged.
    Merge,
    /// A round stayed idle past `stall_minutes` with an agent as its owner.
    Stall,
    /// The daemon did not answer for two minutes.
    DaemonSilent,
    /// The hourly tick.
    Tick,
}

/// Who a round is waiting for, when it is idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundOwner {
    /// The harness itself works on the round: an idle round is not a stall.
    Harness,
    /// An agent is the owner of the round: an idle round is a stall.
    Agent,
}

/// The limits of one supervisor, from its `[supervisors.NAME]` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Most runs started in any one hour.
    pub runs_per_hour: NonZeroU32,
    /// The longest a run may last before it is stopped.
    pub run_length: Duration,
}

/// What the loop does after an event or the end of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Start a model run with these events, in the order they arrived.
    Start(Vec<WakeEvent>),
    /// Nothing starts now: a run goes on, or the queue is empty.
    Wait,
    /// The hourly limit holds the queued events back. `notify` is true for the first refusal of the hour only, so
    /// the human is told once.
    Limited {
        /// Whether this refusal is the first of its hour.
        notify: bool,
    },
}

/// The wake-up state of one supervisor: the run in progress, the queue and the starts of the last hour.
#[derive(Debug, Clone)]
pub struct Supervision {
    /// The limits this supervisor was configured with.
    limits: Limits,
    /// Events that wait for a run to start, in arrival order, one per kind (a repeated kind is already waiting).
    queue: Vec<WakeEvent>,
    /// When the run in progress started, from the same origin as the clock the caller passes in; `None` when idle.
    run_started: Option<Duration>,
    /// The starts of runs within the last hour, oldest first.
    starts: VecDeque<Duration>,
    /// Whether the human was already notified of a refusal in the current hour.
    notified: bool,
}

impl Supervision {
    /// A supervisor with no run, an empty queue and no starts yet.
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            queue: Vec::new(),
            run_started: None,
            starts: VecDeque::new(),
            notified: false,
        }
    }

    /// Records an event at `now` and returns what the loop does with it.
    pub fn offer(&mut self, now: Duration, event: WakeEvent) -> Step {
        // One entry per kind: a model run reads the whole state, so a second Tick or Stall adds nothing. This also
        // keeps the queue at most as long as there are kinds of event.
        if !self.queue.contains(&event) {
            self.queue.push(event);
        }
        self.dispatch(now)
    }

    /// Asks at `now` whether the queue may start now, without a new event: the loop calls it on its tick, so a queue
    /// held back by the hourly limit starts when a slot frees.
    pub fn poll(&mut self, now: Duration) -> Step {
        self.dispatch(now)
    }

    /// Records that the run in progress ended at `now`; returns the step for the events that waited for it.
    pub fn finish(&mut self, now: Duration) -> Step {
        self.run_started = None;
        self.dispatch(now)
    }

    /// The earliest time a held-back queue may start, when the hourly limit holds it back; `None` when no event waits
    /// or the limit does not hold it. A time at or before the caller's clock means a poll now starts the queue.
    #[must_use]
    pub fn next_start(&self) -> Option<Duration> {
        // A limit above `usize::MAX` cannot be reached by any count of starts, so it holds no queue back.
        let limit = usize::try_from(self.limits.runs_per_hour.get()).ok()?;
        if self.run_started.is_some() || self.queue.is_empty() {
            return None;
        }
        // Fewer starts than the limit: nothing holds the queue back. Otherwise the start at this index is the last
        // one the limit counts; once it is an hour old, the queue may start.
        let index = self.starts.len().checked_sub(limit)?;
        self.starts.get(index)?.checked_add(HOUR)
    }

    /// Whether the run in progress has lasted `run_length` at `now`, so the loop must stop it.
    #[must_use]
    pub fn run_expired(&self, now: Duration) -> bool {
        self.run_started
            .is_some_and(|started| now.saturating_sub(started) >= self.limits.run_length)
    }

    /// Starts a run with the queue when no run goes on, the queue is not empty and the hour has a run to spare.
    fn dispatch(&mut self, now: Duration) -> Step {
        if self.run_started.is_some() || self.queue.is_empty() {
            return Step::Wait;
        }
        while self
            .starts
            .front()
            .is_some_and(|oldest| now.saturating_sub(*oldest) >= HOUR)
        {
            self.starts.pop_front();
        }
        // More starts than a u32 holds are certainly above any limit, so an overflow counts as limited.
        let limited =
            u32::try_from(self.starts.len()).map_or(true, |started| started >= self.limits.runs_per_hour.get());
        if limited {
            let notify = !self.notified;
            self.notified = true;
            return Step::Limited { notify };
        }
        self.notified = false;
        self.starts.push_back(now);
        self.run_started = Some(now);
        Step::Start(std::mem::take(&mut self.queue))
    }
}

/// The length of the window in which `runs_per_hour` counts the starts of runs.
const HOUR: Duration = Duration::from_mins(60);

/// The stall event of a round that has been idle for `idle`, when `stall_after` (`stall_minutes`) has passed.
///
/// A round the harness works on is never a stall, whatever its idle time.
#[must_use]
pub fn stall(idle: Duration, owner: RoundOwner, stall_after: Duration) -> Option<WakeEvent> {
    if owner == RoundOwner::Agent && idle > stall_after {
        Some(WakeEvent::Stall)
    } else {
        None
    }
}
