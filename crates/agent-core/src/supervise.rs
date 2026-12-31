//! Pure wake-up rules for `agent supervise`: events, queue, hourly limit, run length and stall detection.

use std::{collections::VecDeque, num::NonZeroU32, time::Duration};

#[cfg(test)]
mod proposal_tests;
#[cfg(test)]
mod tests;

/// The length of the window in which `runs_per_hour` counts the starts of runs.
const HOUR: Duration = Duration::from_mins(60);
/// Individual proposals retained before additional identifiers coalesce into one recovery range.
const MAX_PROPOSAL_WAKES: usize = 16;
/// What woke the supervisor: one event of the list in the wake-up design.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeEvent {
    /// Another supervisor proposed a change, without disclosing any votes.
    Proposal {
        /// The proposal to inspect.
        id: crate::state::ProposalId,
        /// The command name only.
        command: String,
    },
    /// A bounded range of additional saved proposals, possibly including own or settled proposals.
    ProposalBacklog {
        /// The lowest proposal identifier included in the range.
        first: crate::state::ProposalId,
        /// The highest proposal identifier included in the range.
        last: crate::state::ProposalId,
    },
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
    /// An assigned part of the supervisors' room turn.
    Room,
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
    /// The hourly limit holds the queued events back; `notify` is true only for the first refusal of the hour.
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
    /// At most sixteen proposals, one recovery range and one of each unit event, in arrival order.
    queue: Vec<WakeEvent>,
    /// When the run in progress started; `None` when idle.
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
        self.enqueue(event);
        self.dispatch(now)
    }
    /// Coalesces identifiers and overflow ranges so delayed wakes cannot grow without bound.
    fn enqueue(&mut self, mut event: WakeEvent) {
        if let WakeEvent::Proposal { id, .. } = &event {
            if self.queue.iter().any(|queued| match queued {
                WakeEvent::Proposal { id: queued_id, .. } => queued_id == id,
                WakeEvent::ProposalBacklog { first, last } => first <= id && id <= last,
                WakeEvent::Question
                | WakeEvent::Notice
                | WakeEvent::Merge
                | WakeEvent::Stall
                | WakeEvent::DaemonSilent
                | WakeEvent::Room
                | WakeEvent::Tick => false,
            }) {
                return;
            }
            if self
                .queue
                .iter()
                .filter(|queued| matches!(queued, WakeEvent::Proposal { .. }))
                .count()
                >= MAX_PROPOSAL_WAKES
            {
                event = WakeEvent::ProposalBacklog {
                    first: id.clone(),
                    last: id.clone(),
                };
            }
        }
        if let WakeEvent::ProposalBacklog { first, last } = &event {
            for queued in &mut self.queue {
                if let WakeEvent::ProposalBacklog {
                    first: lower,
                    last: upper,
                } = queued
                {
                    if first < lower {
                        *lower = first.clone();
                    }
                    if last > upper {
                        *upper = last.clone();
                    }
                    return;
                }
            }
        }
        if !self.queue.contains(&event) {
            self.queue.push(event);
        }
    }
    /// Checks at `now` whether a held-back queue may start now without a new event.
    pub fn poll(&mut self, now: Duration) -> Step {
        self.dispatch(now)
    }
    /// Records that the run in progress ended at `now` and returns the step for queued events.
    pub fn finish(&mut self, now: Duration) -> Step {
        self.run_started = None;
        self.dispatch(now)
    }
    /// Earliest time a held-back queue may start, or `None` when no event is held back by the hourly limit.
    #[must_use]
    pub fn next_start(&self) -> Option<Duration> {
        // A limit above `usize::MAX` cannot be reached by any count of starts, so it holds no queue back.
        let limit = usize::try_from(self.limits.runs_per_hour.get()).ok()?;
        if self.run_started.is_some() || self.queue.is_empty() {
            return None;
        }
        self.starts
            .get(self.starts.len().checked_sub(limit)?)?
            .checked_add(HOUR)
    }
    /// Whether the run in progress has lasted `run_length` at `now`.
    #[must_use]
    pub fn run_expired(&self, now: Duration) -> bool {
        self.run_started
            .is_some_and(|started| now.saturating_sub(started) >= self.limits.run_length)
    }
    /// Starts a run with the queue when idle, non-empty and within the hourly limit.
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
        if u32::try_from(self.starts.len()).map_or(true, |n| n >= self.limits.runs_per_hour.get()) {
            let notify = !std::mem::replace(&mut self.notified, true);
            return Step::Limited { notify };
        }
        self.notified = false;
        self.starts.push_back(now);
        self.run_started = Some(now);
        Step::Start(std::mem::take(&mut self.queue))
    }
}
/// Returns [`WakeEvent::Stall`] when an agent-owned round has been idle past `stall_after`.
#[must_use]
pub fn stall(idle: Duration, owner: RoundOwner, stall_after: Duration) -> Option<WakeEvent> {
    (owner == RoundOwner::Agent && idle > stall_after).then_some(WakeEvent::Stall)
}
