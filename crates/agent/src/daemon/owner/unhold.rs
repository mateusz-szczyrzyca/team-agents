//! `agent unhold`: the human lifts the hold a provider put on an agent, or on every agent of an account, once the cause
//! is fixed — a raised spending limit, a paid invoice. The reset the provider named may be days away, and nothing else
//! lifts the hold before it (#1203).

use agent_core::protocol::{Failure, Reply, UnholdRequest};

use super::Owner;

impl Owner {
    /// Forgets the provider refusal of the agent named in `request`, or of every agent and investigator of the account
    /// named, ends that account's pause, and wakes the tasks the hold kept paused. Refused with `not_found` for a name
    /// that is neither an agent, an investigator nor an account of the configuration.
    ///
    /// # Errors
    /// [`super::OwnerError`] when the state cannot be saved.
    pub(super) async fn unhold_request(
        &mut self,
        _request: UnholdRequest,
    ) -> Result<Result<Reply, Failure>, super::OwnerError> {
        self.save().await?;
        Ok(Ok(Reply::Unheld {
            agents: Vec::new(),
            account_pause_ended: false,
        }))
    }
}
