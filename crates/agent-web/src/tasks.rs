//! The pages of the tasks: the list `/tasks` of the tasks of the open teams and one task `/task/<id>`. Read-only; every
//! value goes through the escaping builder of this crate.

use std::cmp::Reverse;

use agent_core::history::SequencedRecord;
use agent_core::ids::{TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::local_time::Zone;
use agent_core::state::{Member, State, Team, Timestamp};
use agent_runtime::store::Home;

use crate::closed::is_closed;
use crate::html::{Html, Markup};
use crate::teams::rank;
use crate::when::shown;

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

/// One task of the list: its team, its role and its member.
struct ListedTask<'a> {
    /// The team the task is in.
    team: &'a Team,
    /// The role of the member in the team.
    role: Role,
    /// The member who works in the task.
    member: &'a Member,
}

/// The tasks of the teams that are not closed, active ones first and the newest first inside each group.
fn listed(state: &State) -> Vec<ListedTask<'_>> {
    let mut tasks: Vec<ListedTask<'_>> = Vec::new();
    for team in state.teams().iter().filter(|team| !is_closed(team)) {
        for (role, member) in team.crew().roster() {
            tasks.push(ListedTask { team, role, member });
        }
        for member in team.reviewers() {
            tasks.push(ListedTask {
                team,
                role: Role::Reviewer,
                member,
            });
        }
    }
    tasks.sort_by_key(|listed| {
        (
            rank(listed.member.status()),
            Reverse(listed.member.runs().last().map(|run| run.started_at())),
        )
    });
    tasks
}

/// The list of the tasks of the teams that are not closed, one row each.
pub(crate) fn tasks_markup(state: &State, zone: Zone, now: Option<Timestamp>) -> Markup {
    let mut html = Html::new();
    html.raw("<h1>Tasks</h1>");
    let tasks = listed(state);
    if tasks.is_empty() {
        html.raw("<p data-empty=\"tasks\">No open task.</p>");
        return html.finish();
    }
    html.raw("<table id=\"task-list\"><thead><tr><th>Task</th><th>Agent</th><th>Role</th><th>State</th><th>Last activity</th><th>Team</th></tr></thead><tbody>");
    for listed in &tasks {
        task_row(&mut html, listed, zone, now);
    }
    html.raw("</tbody></table>");
    html.finish()
}

/// Writes the row of one task in the list.
fn task_row(html: &mut Html, listed: &ListedTask<'_>, zone: Zone, now: Option<Timestamp>) {
    let task = listed.member.task();
    html.raw("<tr data-task=\"")
        .attr(task.as_str())
        .raw("\" data-state=\"")
        .attr(listed.member.status().as_str())
        .raw("\"><td data-label=\"Task\"><a href=\"/task/")
        .attr(task.as_str())
        .raw("\">")
        .text(task.as_str())
        .raw("</a></td><td data-label=\"Agent\"><a href=\"/model/")
        .attr(listed.member.agent().name())
        .raw("\">")
        .text(listed.member.agent().name())
        .raw("</a></td><td data-label=\"Role\">")
        .text(listed.role.as_str())
        .raw("</td><td data-label=\"State\">")
        .text(listed.member.status().as_str())
        .raw("</td><td data-label=\"Last activity\">");
    match listed.member.runs().last() {
        Some(run) => {
            html.text(&shown(zone, run.started_at(), now));
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</td><td data-label=\"Team\"><a href=\"/team/")
        .attr(listed.team.id().as_str())
        .raw("\">")
        .text(listed.team.id().as_str())
        .raw("</a></td></tr>");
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
