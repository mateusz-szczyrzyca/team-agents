//! The pages of the tasks: the list `/tasks` of the tasks of the open teams and one task `/task/<id>`. Read-only; every
//! value goes through the escaping builder of this crate.

use agent_core::history::SequencedRecord;
use agent_core::ids::{TaskId, TeamId};
use agent_core::local_time::Zone;
use agent_core::state::{State, Timestamp};
use agent_runtime::store::Home;

use crate::html::{Html, Markup};

/// How many run records one page of the actions of a task shows.
pub(crate) const ACTIONS_PAGE: usize = 100;

/// Why the history could not be read for a task page; the text names no path.
#[derive(Debug, thiserror::Error)]
pub(crate) enum HistoryReadError {
    /// The history file exists but cannot be read.
    #[error("cannot read the history of the harness")]
    Read {
        /// What the history reader said.
        source: agent_runtime::history::ReadError,
    },
    /// The blocking task that reads the history ended without a result.
    #[error("cannot read the history of the harness")]
    Task {
        /// Why the blocking task ended.
        source: tokio::task::JoinError,
    },
}

/// The list of the tasks of the teams that are not closed; stub that shows nothing yet.
pub(crate) fn tasks_markup(_state: &State, _zone: Zone, _now: Option<Timestamp>) -> Markup {
    Html::new().finish()
}

/// The page of one task, or `None` when the state has no task with that ID; stub that answers nothing yet.
pub(crate) fn task_markup(
    _state: &State,
    _task: &TaskId,
    _zone: Zone,
    _now: Option<Timestamp>,
    _records: &[SequencedRecord],
    _before: Option<u64>,
) -> Option<Markup> {
    None
}

/// The records of the history of `team`, in the order they were written; stub that reads nothing yet.
pub(crate) async fn history_of_team(_home: &Home, _team: &TeamId) -> Result<Vec<SequencedRecord>, HistoryReadError> {
    Ok(Vec::new())
}
