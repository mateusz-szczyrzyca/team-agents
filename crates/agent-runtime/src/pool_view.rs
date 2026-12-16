//! Pure selection of worker requests for CLI and dashboard views.

use crate::agentbus::HelperRecord;
use agent_core::ids::{AgentName, TaskId};

/// Requests taken by a worker for one of the member tasks, ordered by request number.
#[must_use]
pub fn served_of_team<'a>(_member_tasks: &[TaskId], _records: &'a [HelperRecord]) -> Vec<&'a HelperRecord> {
    Vec::new()
}

/// The first starting or running request assigned to this worker, if any.
#[must_use]
pub fn serving<'a>(_worker: &AgentName, _records: &'a [HelperRecord]) -> Option<&'a HelperRecord> {
    None
}

#[cfg(test)]
mod tests;
