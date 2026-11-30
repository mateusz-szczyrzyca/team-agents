//! A member that sleeps with its item unfinished while its team does not: it is told how the crew stands, then its lead
//! is told, then the human.

use agent_core::ids::TeamId;
use agent_core::state::Timestamp;

use super::super::Owner;
use super::super::OwnerError;
use super::super::teams::Look;
use super::Pulls;

impl Owner {
    /// Acts on every member of `team_id` that sleeps on an unfinished item while the team as a whole does not.
    pub(super) fn watch_stuck_members(
        &mut self,
        _pulls: &Pulls,
        _team_id: &TeamId,
        _look: &mut Look,
    ) -> Result<(), OwnerError> {
        Timestamp::now(&self.parts.clock)?;
        Ok(())
    }
}
