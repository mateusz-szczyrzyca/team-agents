//! Writing the task author's worker steps before an item's first CLI run.

use agent_core::ids::{RoundId, TaskId};
use agent_core::state::SeededStep;

use super::{Owner, OwnerError};

impl Owner {
    /// Seeds an absent plan for a new item, returning the identities actually written.
    pub(super) async fn seed_worker_plan(
        &self,
        _task: &TaskId,
        _rounds: &[RoundId],
    ) -> Result<Vec<SeededStep>, OwnerError> {
        Ok(Vec::new())
    }
}
