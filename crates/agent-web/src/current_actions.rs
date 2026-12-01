//! The model actions on `/`: one row per running run, with its newest tool call from the history.

use std::path::Path;

use agent_core::history::RunStart;
use agent_core::ids::TeamId;
use agent_core::local_time::Zone;
use agent_core::state::{State, Timestamp};
use agent_runtime::history::ReadError;
use agent_runtime::store::Home;

use crate::html::{Html, Markup};

/// A running run, as the row shows it.
#[derive(Debug)]
pub(crate) struct ActionRow {
    /// The run's start: its team, task, agent, role and rounds.
    pub(crate) start: RunStart,
    /// The newest tool call of the run, when it has made one.
    pub(crate) last: Option<LastAction>,
    /// The item of the run's round when that round is open; `None` otherwise.
    pub(crate) item: Option<String>,
}

/// The newest tool call of a run and what the history says followed it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LastAction {
    /// When the call was seen.
    pub(crate) at: Timestamp,
    /// The call as `kind: what`, with `what` cut to 120 characters.
    pub(crate) text: String,
    /// The outcome: `pending`, `error: <text>` or `no error`.
    pub(crate) result: String,
}

/// The block for `/` and its fragment. Missing or unreadable history shows a line instead of failing the page.
pub(crate) async fn block(home: &Home, state: &State) -> Markup {
    let _ = (home, state);
    Html::new().finish()
}

/// Reads the running runs of `teams` from the history at `path`, without their items.
pub(crate) fn read_rows(path: &Path, teams: &[TeamId]) -> Result<Vec<ActionRow>, ReadError> {
    let _ = (path, teams);
    Ok(Vec::new())
}

/// The section with its rows, newest first; `now` decides how the times are shown.
pub(crate) fn render(rows: &[ActionRow], zone: Zone, now: Option<Timestamp>) -> Markup {
    let _ = (rows, zone, now);
    Html::new().finish()
}

#[cfg(test)]
mod tests;
