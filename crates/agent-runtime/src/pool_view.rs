//! Pure selection of worker requests for CLI and dashboard views.

use crate::agentbus::{DelegationStatus, HelperRecord};
use agent_core::ids::{AgentName, TaskId};

/// Requests taken by a worker for one of the member tasks, ordered by request number.
#[must_use]
pub fn served_of_team<'a>(member_tasks: &[TaskId], records: &'a [HelperRecord]) -> Vec<&'a HelperRecord> {
    let mut served: Vec<_> = records
        .iter()
        .filter(|record| record.entry.worker.is_some() && member_tasks.contains(&record.entry.from_task))
        .collect();
    served.sort_by_key(|record| record.entry.id);
    served
}

/// The first starting or running request assigned to this worker, if any.
#[must_use]
pub fn serving<'a>(worker: &AgentName, records: &'a [HelperRecord]) -> Option<&'a HelperRecord> {
    records.iter().find(|record| {
        record.entry.worker.as_ref() == Some(worker)
            && matches!(
                record.entry.status,
                DelegationStatus::Starting | DelegationStatus::Running
            )
    })
}

#[cfg(test)]
mod tests;
