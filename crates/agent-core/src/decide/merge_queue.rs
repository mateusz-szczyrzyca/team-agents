//! Selects one approved pull request per repository for a daemon look.

use crate::config::RepoName;
use crate::state::{PrNumber, Timestamp};

/// Picks the earliest approval in each repository, breaking ties by the lower PR number.
///
/// Results are ordered by repository name, independently of the input order.
#[must_use]
pub fn merge_queue(approved: &[(RepoName, PrNumber, Timestamp)]) -> Vec<(RepoName, PrNumber)> {
    let mut oldest = std::collections::BTreeMap::new();
    for (repo, pr, at) in approved {
        let candidate = (*at, *pr);
        oldest
            .entry(repo)
            .and_modify(|known| *known = candidate.min(*known))
            .or_insert(candidate);
    }
    oldest.into_iter().map(|(repo, (_, pr))| (repo.clone(), pr)).collect()
}

/// An approved pull request waiting in a repository's queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueCandidate {
    /// The pull request's number.
    pub pr: PrNumber,
    /// When the approving verdict came; `None` for a pull request whose state kept no verdict time, such as a fixing
    /// item whose ledger discarded it.
    pub approved_at: Option<Timestamp>,
}

/// Picks one pull request of `repo` from its `candidates`: the one approved first, ties by the lower number, as
/// [`merge_queue`] does. When any candidate has no verdict time the state cannot say who was approved first, so the lower
/// number alone decides for the repository.
#[must_use]
pub fn next_in_repository(candidates: &[QueueCandidate]) -> Option<PrNumber> {
    if candidates.iter().any(|candidate| candidate.approved_at.is_none()) {
        return candidates.iter().map(|candidate| candidate.pr).min();
    }
    candidates
        .iter()
        .filter_map(|candidate| candidate.approved_at.map(|at| (at, candidate.pr)))
        .min()
        .map(|(_, pr)| pr)
}

#[cfg(test)]
mod tests;
