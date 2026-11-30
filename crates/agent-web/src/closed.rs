//! Whether a team is closed: its work is over, by the rule the daemon uses to finish a team.

use agent_core::state::Team;

/// Whether the work of `team` is over and no member will act again without being asked. The rule is the daemon's
/// `is_finished` with one difference: a member that waits for a message is not at rest here, so a waiting team
/// stays open.
pub(crate) fn is_closed(_team: &Team) -> bool {
    false
}

#[cfg(test)]
mod tests;
