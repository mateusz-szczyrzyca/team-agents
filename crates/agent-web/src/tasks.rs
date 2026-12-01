//! The pages of the tasks: the list `/tasks` of the tasks of the open teams and one task `/task/<id>`. Read-only; every
//! value goes through the escaping builder of this crate.

use std::cmp::Reverse;

use agent_core::decide::shift::worked_secs;
use agent_core::history::{Record, RunStart, SequencedRecord};
use agent_core::ids::{TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::local_time::Zone;
use agent_core::plan::{Plan, StepState};
use agent_core::state::{Member, State, TaskRef, Team, Timestamp};
use agent_runtime::history::{ReadError, Reader};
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
            Reverse(listed.member.runs().last().map(agent_core::state::Run::started_at)),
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

/// The page of one task, or `None` when the state has no task with that ID. `records` is the history of the task's
/// team; `plan` is the task's plan when its file can be read.
pub(crate) fn task_markup(
    state: &State,
    task: &TaskId,
    zone: Zone,
    now: Option<Timestamp>,
    records: &[SequencedRecord],
    before: Option<u64>,
    plan: Option<&Plan>,
) -> Option<Markup> {
    let found = state.find_task(task)?;
    let mut html = Html::new();
    html.raw("<h1>Task ").text(task.as_str()).raw("</h1>");
    facts(&mut html, state, &found, records, now);
    if let Some(plan) = plan {
        plan_steps(&mut html, plan);
    }
    questions(&mut html, found.member, zone, now);
    actions(&mut html, records, task, before, zone, now);
    Some(html.finish())
}

/// The text of the state of a plan step, as the page's `data-state` names it.
const fn step_state_name(state: StepState) -> &'static str {
    match state {
        StepState::Todo => "todo",
        StepState::InHand => "in-hand",
        StepState::Done => "done",
        StepState::GivenUp => "given-up",
    }
}

/// Writes every step of the plan in its order, each with its state; the first step that is not done yet is the current
/// one and carries `aria-current`.
fn plan_steps(html: &mut Html, plan: &Plan) {
    html.raw("<section id=\"task-plan\"><ol>");
    let mut current_written = false;
    for step in plan.steps() {
        let current = !current_written && matches!(step.state(), StepState::Todo | StepState::InHand);
        current_written |= current;
        html.raw("<li data-step=\"")
            .attr(&step.id().to_string())
            .raw("\" data-state=\"")
            .raw(step_state_name(step.state()))
            .raw(if current { "\" aria-current=\"step\">" } else { "\">" })
            .text(&format!("{} {}", step.id(), step.title()))
            .raw("</li>");
    }
    html.raw("</ol></section>");
}

/// The newest run that the history records for `task`, if any.
fn newest_start<'a>(records: &'a [SequencedRecord], task: &TaskId) -> Option<&'a RunStart> {
    records.iter().rev().find_map(|record| match &record.record {
        Record::Run(run) if run.task == *task => Some(run.as_ref()),
        Record::Team(_)
        | Record::Round(_)
        | Record::Run(_)
        | Record::Launch(_)
        | Record::Step(_)
        | Record::RunEnd(_)
        | Record::Changes(_)
        | Record::Snapshot(_)
        | Record::Session(_)
        | Record::Event(_) => None,
    })
}

/// Writes the facts of a task: its agent, account, team, round, worktree, branch, shift and session.
fn facts(html: &mut Html, state: &State, found: &TaskRef<'_>, records: &[SequencedRecord], now: Option<Timestamp>) {
    let member = found.member;
    let task = member.task();
    let newest = newest_start(records, task);
    html.raw("<section id=\"task-facts\"><dl><dt>Agent</dt><dd><a href=\"/model/")
        .attr(member.agent().name())
        .raw("\">")
        .text(member.agent().name())
        .raw("</a></dd><dt>Role</dt><dd>")
        .text(found.role.as_str())
        .raw("</dd><dt>State</dt><dd>")
        .text(member.status().as_str())
        .raw("</dd><dt>Account</dt><dd>");
    match state.session_account(task) {
        Some(account) => {
            html.text(account.as_str());
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</dd><dt>Team</dt><dd><a href=\"/team/")
        .attr(found.team.id().as_str())
        .raw("\">")
        .text(found.team.id().as_str())
        .raw("</a></dd><dt>Round</dt><dd>");
    match member.runs().last().and_then(|run| run.rounds().last()) {
        Some(round) => {
            html.raw("<a href=\"/round/")
                .attr(round.as_str())
                .raw("\">")
                .text(round.as_str())
                .raw("</a>");
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</dd><dt>Worktree</dt><dd>");
    match newest {
        Some(run) => {
            html.text(&run.worktree.as_path().display().to_string());
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</dd><dt>Branch</dt><dd>");
    match newest {
        Some(run) => {
            html.text(run.branch.as_str());
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</dd><dt>Shift</dt><dd>");
    match now {
        Some(now) => {
            let minutes = worked_secs(member, now) / 60;
            html.text(&format!("{}h {:02}m", minutes / 60, minutes % 60));
        }
        None => {
            html.raw("unknown");
        }
    }
    html.raw("</dd><dt>Session</dt><dd>");
    match member.last_session() {
        Some(session) => {
            html.text(&session.to_string());
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</dd></dl></section>");
}

/// Writes the questions files of a task, oldest first, each with its number, its time and whether it is answered.
fn questions(html: &mut Html, member: &Member, zone: Zone, now: Option<Timestamp>) {
    html.raw("<section id=\"task-questions\"><ol>");
    for question in member.questions() {
        html.raw("<li data-question=\"")
            .text(&question.number().to_string())
            .raw("\" data-state=\"")
            .raw(if question.is_open() { "open" } else { "answered" })
            .raw("\">Questions ")
            .text(&question.number().to_string())
            .raw(", asked ")
            .text(&shown(zone, question.asked_at(), now))
            .raw("</li>");
    }
    html.raw("</ol></section>");
}

/// Writes the run records of `task`, newest first, a page of [`ACTIONS_PAGE`] from the record `before` (or from the
/// newest one), each with its prompt folded. The link to the next page names the oldest record of this one.
fn actions(
    html: &mut Html,
    records: &[SequencedRecord],
    task: &TaskId,
    before: Option<u64>,
    zone: Zone,
    now: Option<Timestamp>,
) {
    let mut runs: Vec<(u64, &RunStart)> = records
        .iter()
        .filter_map(|record| match &record.record {
            Record::Run(run) if run.task == *task => Some((record.sequence, run.as_ref())),
            Record::Team(_)
            | Record::Round(_)
            | Record::Run(_)
            | Record::Launch(_)
            | Record::Step(_)
            | Record::RunEnd(_)
            | Record::Changes(_)
            | Record::Snapshot(_)
            | Record::Session(_)
            | Record::Event(_) => None,
        })
        .filter(|(sequence, _)| before.is_none_or(|before| *sequence < before))
        .collect();
    runs.sort_by_key(|(sequence, _)| Reverse(*sequence));
    html.raw("<section id=\"actions\"><ol>");
    for (_, run) in runs.iter().take(ACTIONS_PAGE) {
        html.raw("<li data-run=\"")
            .attr(run.run.as_str())
            .raw("\"><span>")
            .text(&shown(zone, run.at, now))
            .raw("</span> <span>")
            .text(run.agent.name.as_str())
            .raw("</span><details><summary>Prompt</summary><pre>")
            .text(&run.prompt)
            .raw("</pre></details></li>");
    }
    html.raw("</ol>");
    if runs.len() > ACTIONS_PAGE {
        let oldest_shown = runs.get(ACTIONS_PAGE - 1).map(|(sequence, _)| *sequence);
        if let Some(sequence) = oldest_shown {
            html.raw("<p><a href=\"/task/")
                .attr(task.as_str())
                .raw("?before=")
                .text(&sequence.to_string())
                .raw("\">older runs</a></p>");
        }
    }
    html.raw("</section>");
}

/// The records of the history of `team`, in the order they were written; empty when no history exists yet. The
/// history is read on a blocking thread, as SQLite may wait for the daemon's writes.
pub(crate) async fn history_of_team(home: &Home, team: &TeamId) -> Result<Vec<SequencedRecord>, HistoryReadError> {
    let path = home.history_file();
    let team = team.clone();
    let read = tokio::task::spawn_blocking(move || {
        // The history is only read, so a file that is not there is the specified start of a home.
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let reader = match Reader::open(&path) {
            Ok(reader) => reader,
            // A history no daemon has written to yet has no record of the team.
            Err(ReadError::Empty { .. }) => return Ok(Vec::new()),
            Err(source) => return Err(HistoryReadError::Read { source }),
        };
        reader
            .team_records(&team)
            .map_err(|source| HistoryReadError::Read { source })
    })
    .await;
    match read {
        Ok(result) => result,
        Err(source) => Err(HistoryReadError::Task { source }),
    }
}
