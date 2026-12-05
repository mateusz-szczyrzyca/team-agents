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

#[cfg(test)]
mod tests;
