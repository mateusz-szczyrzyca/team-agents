//! The pages of the teams: the list `/teams` and one team `/team/<id>`.

use agent_core::ids::TeamId;
use agent_core::local_time::Zone;
use agent_core::state::State;

/// The HTML of the teams list: every team, active ones first and closed ones last.
pub(crate) fn teams_body(state: &State, zone: Zone) -> String {
    let _ = (state, zone);
    String::new()
}

/// The HTML of one team, or `None` when the state has no team with `id`.
pub(crate) fn team_body(state: &State, id: &TeamId, zone: Zone) -> Option<String> {
    let _ = (state, id, zone);
    None
}

#[cfg(test)]
mod tests;
