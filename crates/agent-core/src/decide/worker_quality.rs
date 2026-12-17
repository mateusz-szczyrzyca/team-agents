//! Recent worker results that make the pool serve a worker last.

use crate::ids::AgentName;
use std::collections::BTreeSet;

/// The quality of an ended try that can be judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judged {
    /// A check passed and a commit or report was delivered.
    Good,
    /// A check failed or a holder rejected or corrected the result.
    Bad,
}

/// One judged ended try; slices of outcomes are ordered oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Worker that performed this try.
    pub worker: AgentName,
    /// Request whose holder may have rated the result.
    pub request: String,
    /// Quality of the try before applying its holder's rating.
    pub judged: Judged,
}

/// Minimum judged results needed before a worker can be served last.
pub const MIN_JUDGED: usize = 4;

/// Classifies an ended try; conflicts, interruptions and unknown outcomes cannot be judged.
#[must_use]
pub fn judged(_outcome: &str) -> Option<Judged> {
    None
}

/// Workers whose latest `last` judged results reach `poor_percent` bad results, with at least
/// [`MIN_JUDGED`] results. Requests in `rated_bad` count as bad regardless of their outcome.
/// Zero `last` disables judgement. Outcomes must be ordered oldest first.
#[must_use]
pub fn poor_workers(
    _outcomes: &[Outcome],
    _rated_bad: &BTreeSet<String>,
    _last: u32,
    _poor_percent: u8,
) -> BTreeSet<AgentName> {
    BTreeSet::new()
}

#[cfg(test)]
mod tests;
