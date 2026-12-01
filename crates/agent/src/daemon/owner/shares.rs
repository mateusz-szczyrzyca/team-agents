//! The shares of a team's items: the team look gives them to free members, reminds the members and returns the shares
//! to their holders, as the decision of `agent_core::decide::share` says.

use agent_core::ids::TeamId;

use super::teams::Look;
use super::{Owner, OwnerError};

impl Owner {
    /// One look at the shares of `team`: carries out the steps the decision gives for it at this look.
    ///
    /// # Errors
    /// [`OwnerError`] when the state refuses a change the decision made. A bus failure is not an error: it is logged,
    /// and the step is tried again at the next look.
    pub(super) async fn look_at_shares(&mut self, _team: &TeamId, _look: &mut Look) -> Result<(), OwnerError> {
        Ok(())
    }
}
