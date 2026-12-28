//! Pure supervisor turn selection and progress, without waking or running any supervisor.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::config::{Config, SupervisionSettings, SupervisorName};
use crate::state::{RoomId, Timestamp};

/// Whether the current supervisor's carrying run has started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Phase {
    /// Waiting for an existing run to finish, or for a run slot.
    Queued,
    /// The run carrying this part has actually started.
    Running {
        /// Start of the carrying run, from which the response deadline is measured.
        started: Timestamp,
    },
}

/// An open turn with exactly one current supervisor and its remaining participants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct Turn {
    /// The human entry that opened this turn.
    first: RoomId,
    /// The newest human entry joined to this turn.
    latest: RoomId,
    /// The only supervisor currently permitted to finish a part.
    current: SupervisorName,
    /// Supervisors still to answer, in declaration order.
    remaining: VecDeque<SupervisorName>,
    /// Queueing or the start time of the carrying run.
    phase: Phase,
}

impl Turn {
    /// The human entry that opened this turn.
    #[must_use]
    pub fn first(&self) -> &RoomId {
        &self.first
    }

    /// The newest human entry joined to this turn.
    #[must_use]
    pub fn latest(&self) -> &RoomId {
        &self.latest
    }

    /// Joins a newer human entry without restarting the current part or changing participants.
    pub fn join(&mut self, message: RoomId) {
        if message > self.latest {
            self.latest = message;
        }
    }

    /// Selects one named supervisor or all configured supervisors in declaration order.
    /// Returns `None` when no supervisor is selected, including an unknown name.
    pub fn open(config: &Config, message: RoomId, target: Option<&SupervisorName>) -> Option<Self> {
        let mut remaining: VecDeque<_> = match target {
            Some(name) => config
                .supervisor_order()
                .iter()
                .filter(|candidate| *candidate == name)
                .cloned()
                .collect(),
            None => config.supervisor_order().iter().cloned().collect(),
        };
        Some(Self {
            current: remaining.pop_front()?,
            remaining,
            first: message.clone(),
            latest: message,
            phase: Phase::Queued,
        })
    }

    /// The supervisor whose part is queued or running.
    #[must_use]
    pub fn current(&self) -> &SupervisorName {
        &self.current
    }

    /// The current part's run status.
    #[must_use]
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// Marks the carrying run's start; repeated acknowledgement preserves its original deadline.
    pub fn started(mut self, at: Timestamp) -> Self {
        match self.phase {
            Phase::Queued => self.phase = Phase::Running { started: at },
            Phase::Running { .. } => {}
        }
        self
    }

    /// Whether a running part has reached its configured deadline at the supplied time.
    /// Queued parts never expire, and a clock before the start is not a timeout.
    #[must_use]
    pub fn expired(&self, now: Timestamp, settings: &SupervisionSettings) -> bool {
        match self.phase {
            Phase::Queued => false,
            Phase::Running { started } => {
                // Timestamp years are bounded to 0000..=9999 and turn minutes to 1..=60.
                now.as_utc() - started.as_utc() >= time::SignedDuration::minutes(i64::from(settings.turn_minutes()))
            }
        }
    }

    /// Finishes this part and queues the next, or closes the completed turn.
    pub fn advance(mut self) -> Option<Self> {
        self.current = self.remaining.pop_front()?;
        self.phase = Phase::Queued;
        Some(self)
    }
}

#[cfg(test)]
mod tests;
