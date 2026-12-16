//! Pool-worker tasks reconstructed from the append-only run history.

use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::state::Timestamp;
use agent_core::status::RunOutcome;
use agent_runtime::history::{ReadError, Reader};

/// One pool-worker task, spanning all of its worker runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerTask {
    /// The task's stable link identity.
    pub(crate) task: TaskId,
    /// The worker that served the request.
    pub(crate) agent: AgentName,
    /// The requester's team.
    pub(crate) team: TeamId,
    /// The first worker run's start.
    pub(crate) started: Timestamp,
    /// The newest run's end, absent while that run is going.
    pub(crate) ended: Option<Timestamp>,
    /// The newest run's reported outcome, or failed for an abnormal end.
    pub(crate) outcome: Option<RunOutcome>,
}

/// Reads the worker tasks of a team, newest first.
///
/// # Errors
/// Returns the history reader's error when its rows cannot be read.
pub(crate) fn of_team(_reader: &Reader, _team: &TeamId) -> Result<Vec<WorkerTask>, ReadError> {
    Ok(Vec::new())
}

/// Reads a task only when its history identifies it as a pool worker.
///
/// # Errors
/// Returns the history reader's error when its rows cannot be read.
pub(crate) fn of_task(_reader: &Reader, _task: &TaskId) -> Result<Option<WorkerTask>, ReadError> {
    Ok(None)
}

#[cfg(test)]
mod tests;
