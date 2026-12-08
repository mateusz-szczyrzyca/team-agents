//! The "Teams now" section on `/`, below the gauges: for each open team, its counts, its open rounds and its tasks,
//! as three tables. A task that runs shows the newest tool call of its run, cut to a line.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use agent_core::local_time::Zone;
use agent_core::round_work::DraftPull;
use agent_core::ids::RoundId;
use agent_core::state::{State, Team, Timestamp};
use agent_runtime::github::RepoSlug;
use agent_runtime::store::Home;

use crate::html::{Html, Markup};
use crate::running_now::RunningRow;

/// What the section shows of one open team: read by [`block`], rendered by [`render`].
#[derive(Debug)]
pub(crate) struct TeamFacts<'a> {
    /// The team itself.
    pub(crate) team: &'a Team,
    /// The GitHub repository of the lead's Git configuration; `None` when it is unknown.
    pub(crate) repo: Option<RepoSlug>,
    /// The draft status of each open round that has a pull request; a missing round counts as not a draft.
    pub(crate) drafts: BTreeMap<RoundId, DraftPull>,
}

/// The section with its three tables per open team. `rows` are the newest tool calls of the running runs.
pub(crate) fn render(_teams: &[TeamFacts<'_>], _rows: &[RunningRow], _zone: Zone, _now: Option<Timestamp>) -> Markup {
    Html::new().finish()
}

/// The section for `/` and its fragment, read from `state` and the history under `home`. A missing or unreadable
/// history leaves the `Doing` cells empty; an unavailable Git origin or draft state leaves the plain PR label.
pub(crate) async fn block(_home: &Home, _state: &State) -> Markup {
    Html::new().finish()
}
