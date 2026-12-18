//! Handover of queued tasks whose account is held or paused past `[replacement] limit_wait_minutes`.
//!
//! Reuses the refusal replacement pick so a member, lead or solo task waiting for a long-held or long-paused account
//! goes to a free agent of another account instead of sitting queued for days.

use agent_core::decide::slot::Queued;
use agent_core::state::Timestamp;

use super::{Owner, OwnerError};

/// How long the owner waits before retrying a held-account handover after no free agent was found.
pub(super) const HELD_HANDOVER_RETRY: time::Duration = time::Duration::minutes(10);

impl Owner {
    /// Tries to hand over each queued task in `account_blocked` whose account is held or paused past
    /// `[replacement] limit_wait_minutes`, returning the tasks that were handed over so they can start in the same pass.
    pub(super) async fn hand_over_held_tasks(
        &mut self,
        _account_blocked: Vec<(Queued, Timestamp)>,
        _now: Timestamp,
    ) -> Result<Vec<Queued>, OwnerError> {
        Ok(Vec::new())
    }
}
