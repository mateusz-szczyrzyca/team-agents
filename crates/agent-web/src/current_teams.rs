//! The current teams, projected from read-only harness records.

use agent_core::round_work::DraftPull;
use agent_core::state::Team;
use agent_runtime::github::RepoSlug;

/// A team's state and optional facts from its local files.
#[derive(Debug)]
struct TeamRow<'a> {
    /// The authoritative team record.
    team: &'a Team,
    /// First unfinished step of the current holder, when known.
    step: Option<String>,
    /// GitHub destination parsed from local Git configuration.
    repo: Option<RepoSlug>,
    /// Draft status reconstructed from recorded round events.
    draft: DraftPull,
}

fn render(_rows: &[TeamRow<'_>]) -> String {
    String::new()
}

#[cfg(test)]
mod tests;
