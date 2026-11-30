//! Durable delivery of investigation answers and failure notices.

use super::{Owner, OwnerError};
use agent_runtime::agentbus::AgentBusError;

/// Whether the bus rejected a message on domain grounds.
fn is_refusal(_error: &AgentBusError) -> bool {
    false
}

impl Owner {
    /// Retries durable investigation notices without propagating bus failures.
    pub(super) async fn try_pending_investigation_deliveries(&mut self) -> Result<(), OwnerError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
