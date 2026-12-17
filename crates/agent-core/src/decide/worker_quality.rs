//! Recent worker results that make the pool serve a worker last.

use crate::ids::AgentName;
use std::collections::{BTreeMap, BTreeSet};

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
pub fn judged(outcome: &str) -> Option<Judged> {
    match outcome {
        "brought" | "report" => Some(Judged::Good),
        "again" | "returned" => Some(Judged::Bad),
        _ => None,
    }
}

/// Workers whose latest `last` judged results reach `poor_percent` bad results, with at least
/// [`MIN_JUDGED`] results. Requests in `rated_bad` count as bad regardless of their outcome.
/// Zero `last` disables judgement. Outcomes must be ordered oldest first.
#[must_use]
pub fn poor_workers(
    outcomes: &[Outcome],
    rated_bad: &BTreeSet<String>,
    last: u32,
    poor_percent: u8,
) -> BTreeSet<AgentName> {
    if last == 0 {
        return BTreeSet::new();
    }
    let mut windows: BTreeMap<&AgentName, (u32, Vec<Judged>)> = BTreeMap::new();
    for outcome in outcomes.iter().rev() {
        let (count, window) = windows.entry(&outcome.worker).or_default();
        if *count < last {
            *count = count.saturating_add(1);
            window.push(if rated_bad.contains(&outcome.request) {
                Judged::Bad
            } else {
                outcome.judged
            });
        }
    }
    windows
        .into_iter()
        .filter_map(|(worker, (count, window))| {
            // Each window contains at most u32::MAX results; the percentage products fit u64.
            let bad = window.iter().fold(0_u64, |bad, quality| {
                bad.saturating_add(u64::from(*quality == Judged::Bad))
            });
            (window.len() >= MIN_JUDGED && bad * 100 >= u64::from(poor_percent) * u64::from(count))
                .then(|| worker.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests;
