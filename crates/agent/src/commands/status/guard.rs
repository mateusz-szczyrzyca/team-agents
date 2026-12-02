//! The lines of `agent status <task>` that tell the commit guard did not hold in the last run of the task.

use agent_core::ids::{RunId, TaskId};
use agent_runtime::store::Home;

#[cfg(test)]
mod tests;

/// The guard lines of the newest run of `task`: empty when that run left no note.
#[must_use]
pub(crate) fn lines(_home: &Home, _task: &TaskId) -> String {
    String::new()
}

/// The guard lines of the run `run` of `task`, from the notes in its run directory.
#[must_use]
pub(crate) fn lines_of_run(_home: &Home, _task: &TaskId, _run: &RunId) -> String {
    String::new()
}
