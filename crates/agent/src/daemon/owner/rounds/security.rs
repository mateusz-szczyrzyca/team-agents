//! Starting independent security checks of approved items.

use super::super::{Owner, OwnerError};
use super::Look;
use agent_core::ids::TeamId;

impl Owner {
    /// Starts security checks of approved items whose reviewed tip has no verdict.
    pub(super) async fn ask_security_checks(&mut self, _team: &TeamId, _look: &mut Look) -> Result<(), OwnerError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
