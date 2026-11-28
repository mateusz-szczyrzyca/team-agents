//! Pure decision for handling pull requests that were merged on GitHub outside the daemon's regular merge flow.

use crate::state::ItemPhase;

/// The state of a pull request observed on GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullSeen {
    /// The pull request is still open.
    Open,
    /// The pull request was merged on GitHub.
    Merged,
    /// The pull request was closed on GitHub without being merged.
    Closed,
}

/// The next step for an item whose pull request was observed on GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergedStep {
    /// Complete the item as merged.
    Complete,
    /// Leave the item as it was.
    Leave,
}

/// Decides whether an observed pull request completes the item or leaves it in its phase.
///
/// Only items in [`ItemPhase::InReview`] or [`ItemPhase::Fixing`] whose pull request was merged
/// are completed; approved items are left to the daemon's normal merge handling.
#[must_use]
pub fn merged_step(phase: &ItemPhase, seen: PullSeen) -> MergedStep {
    match (phase, seen) {
        (ItemPhase::InReview { .. } | ItemPhase::Fixing { .. }, PullSeen::Merged) => MergedStep::Complete,
        (ItemPhase::InReview { .. } | ItemPhase::Fixing { .. }, PullSeen::Open | PullSeen::Closed)
        | (
            ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Approved { .. } | ItemPhase::Done { .. },
            PullSeen::Open | PullSeen::Merged | PullSeen::Closed,
        ) => MergedStep::Leave,
    }
}

#[cfg(test)]
mod tests;
