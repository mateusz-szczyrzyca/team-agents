//! Decides whether a team's recorded inactivity permits automatic removal.

use std::time::Duration;

use crate::state::Timestamp;

/// A reason that work cannot currently advance and must be preserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// No exemption; unanswered human questions are included here.
    None,
    /// A task or a check still runs.
    Running,
    /// Work is queued for the harness to assign or start an agent.
    Queued,
    /// The human paused or stopped a task.
    Human,
    /// A provider's quota or rate limit has not reset.
    Provider,
    /// A round waits for another team's pull request to merge.
    ExternalMerge,
}

/// Whether the owner may attempt its normal safe removal procedure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Keep the team, either exempt, recently active, or disabled by configuration.
    Keep,
    /// Attempt removal; its safeguards may still refuse it.
    Remove,
}

/// Compares the supplied clock with the last run or branch activity.
/// A zero limit disables removal; future activity never counts as idle.
#[must_use]
pub fn decide(now: Timestamp, last: Timestamp, limit: Duration, hold: Hold) -> Decision {
    if limit.is_zero() || hold != Hold::None || now < last {
        return Decision::Keep;
    }
    if (now.as_utc() - last.as_utc()).unsigned_abs() >= limit {
        Decision::Remove
    } else {
        Decision::Keep
    }
}

/// Whether the idle scan measured free disk space below `disk.low_free_gb` with `[disk] reclaim` on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskReclaim {
    /// Whether the measured free space is below `disk.low_free_gb`.
    pub low: bool,
    /// Whether `[disk] reclaim` is on.
    pub reclaim: bool,
}

impl DiskReclaim {
    /// Whether reclamation can shorten the idle bound now: the switch is on and free space is below the limit.
    #[must_use]
    pub const fn active(self) -> bool {
        self.low && self.reclaim
    }
}

/// Whether a team has finished its work and may be removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamState {
    /// The team still has unfinished work.
    Unfinished,
    /// The team has finished all its work.
    Finished,
}

impl From<bool> for TeamState {
    fn from(finished: bool) -> Self {
        if finished { Self::Finished } else { Self::Unfinished }
    }
}

/// Decides whether the idle scan may attempt removal when reclamation may shorten a finished team's idle bound.
/// A finished team without a hold is due at once when [`DiskReclaim::active`]; otherwise [`decide`] decides.
#[must_use]
pub fn decide_reclaim<S: Into<TeamState>>(
    now: Timestamp,
    last: Timestamp,
    limit: Duration,
    hold: Hold,
    state: S,
    disk: DiskReclaim,
) -> Decision {
    if state.into() == TeamState::Finished && disk.active() && hold == Hold::None {
        return Decision::Remove;
    }
    decide(now, last, limit, hold)
}

#[cfg(test)]
mod tests;
