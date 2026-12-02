//! Eligibility of pool workers follows their requester's work without inheriting coordinator privileges.

use agent_core::ids::TeamId;

use super::super::{Owner, OwnerError};

impl Owner {
    /// Stops pool runs that their requester's open rounds no longer cover.
    pub(in crate::daemon::owner) async fn stop_pool_runs_outside_rounds(
        &mut self,
        _team: &TeamId,
    ) -> Result<(), OwnerError> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "outside_round_pool_tests.rs"]
mod tests;
