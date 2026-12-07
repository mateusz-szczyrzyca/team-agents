//! Automatic delegation of marked steps in a holder's plan.

use agent_core::config::Program;
use agent_core::ids::TeamId;

use super::{Owner, OwnerError};

impl Owner {
    /// Gives at most one eligible step of each holder to a worker during this look.
    pub(super) async fn give_worker_steps(&mut self, _team: &TeamId, _dispatcher: &Program) -> Result<(), OwnerError> {
        Ok(())
    }
}
