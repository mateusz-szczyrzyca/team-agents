//! Pure supervisor turn selection and progress, without waking or running any supervisor.

use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::config::{Config, SupervisionSettings, SupervisorName};
use crate::protocol::ControlToken;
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
#[serde(try_from = "TurnWire")]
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
    /// Credential of the running carrier; absent in legacy persisted turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credential: Option<ControlToken>,
}

/// Serialized turn fields checked before creating a valid turn.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnWire {
    /// Opening human entry.
    first: RoomId,
    /// Newest human entry, never older than the opening entry.
    latest: RoomId,
    /// Current participant, excluded from the remaining participants.
    current: SupervisorName,
    /// Distinct participants still to answer.
    remaining: VecDeque<SupervisorName>,
    /// Carrying run status.
    phase: Phase,
    /// Optional credential from state written by credential-aware daemons.
    #[serde(default)]
    credential: Option<ControlToken>,
}

/// Persisted turn bounds or participants violate the turn invariants.
#[derive(Debug, thiserror::Error)]
#[error("invalid supervisor turn message order or repeated participant")]
struct InvalidTurn;

impl TryFrom<TurnWire> for Turn {
    type Error = InvalidTurn;

    fn try_from(raw: TurnWire) -> Result<Self, Self::Error> {
        let mut participants = BTreeSet::new();
        if raw.latest < raw.first
            || (raw.phase == Phase::Queued && raw.credential.is_some())
            || !std::iter::once(&raw.current)
                .chain(&raw.remaining)
                .all(|name| participants.insert(name))
        {
            return Err(InvalidTurn);
        }
        Ok(Self {
            first: raw.first,
            latest: raw.latest,
            current: raw.current,
            remaining: raw.remaining,
            phase: raw.phase,
            credential: raw.credential,
        })
    }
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
    #[must_use]
    pub fn open(config: &Config, message: RoomId, target: Option<&SupervisorName>) -> Option<Self> {
        Self::open_at(config, message, target, Timestamp::EPOCH, Timestamp::EPOCH)
    }

    /// Selects supervisors like [`Turn::open`], putting the current lead first under [`crate::config::Agreement::Lead`].
    #[must_use]
    pub fn open_at(
        config: &Config,
        message: RoomId,
        target: Option<&SupervisorName>,
        since: Timestamp,
        now: Timestamp,
    ) -> Option<Self> {
        let mut names: Vec<SupervisorName> = match target {
            Some(name) => config
                .supervisor_order()
                .iter()
                .filter(|candidate| *candidate == name)
                .cloned()
                .collect(),
            None => config.supervisor_order().to_vec(),
        };
        if config.supervision().agreement() == crate::config::Agreement::Lead
            && let Some(lead) = crate::decide::agreement::current_lead(
                config.supervisor_order(),
                config.supervision().lead_hours(),
                since,
                now,
            )
            && let Some(index) = names.iter().position(|name| name == lead)
        {
            let lead = names.remove(index);
            names.insert(0, lead);
        }
        let mut remaining: VecDeque<_> = names.into();
        Some(Self {
            current: remaining.pop_front()?,
            remaining,
            first: message.clone(),
            latest: message,
            phase: Phase::Queued,
            credential: None,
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

    /// The credential of the current carrying run, absent on legacy running turns.
    #[must_use]
    pub const fn credential(&self) -> Option<&ControlToken> {
        self.credential.as_ref()
    }

    /// Attaches a credential only to a running part, preserving an existing credential.
    pub fn with_credential(mut self, credential: ControlToken) -> Self {
        if matches!(self.phase, Phase::Running { .. }) && self.credential.is_none() {
            self.credential = Some(credential);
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
    #[must_use]
    pub fn advance(mut self) -> Option<Self> {
        self.current = self.remaining.pop_front()?;
        self.phase = Phase::Queued;
        self.credential = None;
        Some(self)
    }

    /// Drops participants absent from configuration, preserving a surviving current run's deadline.
    #[must_use]
    pub fn reconcile_configured(mut self, config: &Config) -> (Option<Self>, Vec<SupervisorName>) {
        let mut removed = Vec::new();
        self.remaining.retain(|name| {
            let keep = config.supervisors().contains_key(name);
            if !keep {
                removed.push(name.clone());
            }
            keep
        });
        if !config.supervisors().contains_key(&self.current) {
            removed.insert(0, self.current.clone());
            return (self.advance(), removed);
        }
        (Some(self), removed)
    }
}

#[cfg(test)]
mod reconcile_tests;
#[cfg(test)]
mod tests;
