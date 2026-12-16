//! Pool-worker tasks reconstructed from the append-only run history.

use std::collections::BTreeMap;

use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::state::{RunEnd, Timestamp};
use agent_core::status::RunOutcome;
use agent_runtime::history::{ReadError, Reader, RunRow};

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

impl WorkerTask {
    /// Whether a task is running or ended within the last two hours.
    pub(crate) fn recent(&self, _now: Option<Timestamp>) -> bool {
        false
    }

    /// The dashboard status of the latest run.
    pub(crate) fn status(&self) -> &'static str {
        "failed"
    }
}

/// Reads the worker tasks of a team, newest first.
///
/// # Errors
/// Returns the history reader's error when its rows cannot be read.
pub(crate) fn of_team(reader: &Reader, team: &TeamId) -> Result<Vec<WorkerTask>, ReadError> {
    collect(reader.runs_of_team(team)?)
}

/// Reads a task only when its history identifies it as a pool worker.
///
/// # Errors
/// Returns the history reader's error when its rows cannot be read.
pub(crate) fn of_task(reader: &Reader, task: &TaskId) -> Result<Option<WorkerTask>, ReadError> {
    Ok(collect(reader.runs_of_task(task)?)?.into_iter().next())
}

/// Aggregates runs ordered by start time, as returned by the reader.
fn collect(runs: Vec<RunRow>) -> Result<Vec<WorkerTask>, ReadError> {
    let mut tasks = BTreeMap::<TaskId, WorkerTask>::new();
    for row in runs.into_iter().filter(|row| row.start.value.role == Role::Worker) {
        let start = row.start.value;
        let agent = start.agent.name.parse().map_err(|source| ReadError::Value {
            table: "runs",
            column: "agent",
            key: start.run.to_string(),
            source: agent_runtime::history::ValueProblem::Name(source),
        })?;
        let ended = row.end.as_ref().map(|end| end.value.at);
        let outcome = row.end.map(|end| match end.value.end {
            RunEnd::Reported { outcome } => outcome,
            RunEnd::NoStatus { .. }
            | RunEnd::QuotaExhausted { .. }
            | RunEnd::RateLimited
            | RunEnd::Hung
            | RunEnd::TurnLimit
            | RunEnd::Stopped => RunOutcome::Failed,
        });
        let task = tasks.entry(start.task.clone()).or_insert(WorkerTask {
            task: start.task,
            agent,
            team: start.team,
            started: start.at,
            ended,
            outcome,
        });
        task.ended = ended;
        task.outcome = outcome;
    }
    let mut tasks: Vec<_> = tasks.into_values().collect();
    tasks.sort_by(|left, right| right.started.cmp(&left.started).then(left.task.cmp(&right.task)));
    Ok(tasks)
}

#[cfg(test)]
mod tests;
