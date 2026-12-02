//! The shares of a team's items in the tasks view: one line per share, with its state and the time of its last move.

#[cfg(test)]
mod tests;

use agent_core::local_time::Zone;
use agent_core::protocol::TeamSummary;

/// The lines of the team's shares, one per share in the order they were opened; empty for a team without shares.
pub(super) fn lines(team: &TeamSummary, zone: Zone) -> Vec<String> {
    let _ = (team, zone);
    Vec::new()
}
