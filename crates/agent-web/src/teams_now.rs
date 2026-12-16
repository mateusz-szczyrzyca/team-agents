//! The "Teams now" section on `/`, below the gauges: for each open team, its counts, its open rounds and its tasks,
//! as three tables. A task that runs shows the newest tool call of its run, cut to a line.

#[cfg(test)]
mod tests;

use std::cmp::Reverse;
use std::collections::BTreeMap;

use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_core::local_time::Zone;
use agent_core::protocol::{MemberSummary, TeamSummary};
use agent_core::round_work::DraftPull;
use agent_core::state::{ItemPhase, Round, State, Team, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::github::RepoSlug;
use agent_runtime::store::Home;

use crate::clock::{machine_zone, page_clock};
use crate::closed::is_closed;
use crate::current_teams::{origin, pull, recorded_draft};
use crate::html::{Html, Markup};
use crate::pool_runs::{self, LoadError, Scope, WorkerTask};
use crate::running_now::{RunningRow, What, read_rows};
use crate::state_word::state_word;
use crate::task_order::{RunTimes, task_order};
use crate::when::shown;

/// The longest text a `Doing` cell shows; a longer one is cut to this many characters with `…` at the end.
const CUT_TO: usize = 50;

/// The line of a task whose run has not made a tool call yet.
const STARTING: &str = "starting";

/// The line of the section when no team is open.
const NO_TEAM: &str = "No team is working.";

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

/// The section with its three tables per open team, newest team first. `rows` are the newest tool calls of the
/// running runs; a task without a row shows an empty `Doing` cell.
#[cfg(test)]
pub(crate) fn render(teams: &[TeamFacts<'_>], rows: &[RunningRow], zone: Zone, now: Option<Timestamp>) -> Markup {
    render_with_pool(teams, rows, &Ok(Vec::new()), zone, now)
}

/// The same section with optional history-backed worker tasks.
#[cfg(test)]
fn render_with_pool(
    teams: &[TeamFacts<'_>],
    rows: &[RunningRow],
    workers: &Result<Vec<WorkerTask>, LoadError>,
    zone: Zone,
    now: Option<Timestamp>,
) -> Markup {
    render_with_records(teams, rows, workers, zone, now, &crate::pool::View::default())
}

/// The team section with the page's single request snapshot.
fn render_with_records(
    teams: &[TeamFacts<'_>],
    rows: &[RunningRow],
    workers: &Result<Vec<WorkerTask>, LoadError>,
    zone: Zone,
    now: Option<Timestamp>,
    pool: &crate::pool::View,
) -> Markup {
    let mut open: Vec<&TeamFacts<'_>> = teams.iter().filter(|facts| !is_closed(facts.team)).collect();
    open.sort_by_key(|facts| Reverse(facts.team.created_at()));
    let mut html = Html::new();
    html.raw("<section id=\"teams-now\" hx-get=\"/fragment/teams-now\" hx-trigger=\"sse:state, sse:tick\" hx-swap=\"outerHTML\"><h2>Teams now</h2>");
    pool.warning(&mut html);
    if open.is_empty() {
        html.raw("<p>").text(NO_TEAM).raw("</p>");
    }
    let tasks = if let Ok(tasks) = workers {
        tasks.as_slice()
    } else {
        html.trusted(&pool_runs::block(
            workers.as_deref(),
            zone,
            now,
            &crate::pool::View::default(),
        ));
        &[]
    };
    for facts in open {
        render_team(&mut html, facts, rows, tasks, zone, now, pool);
    }
    html.raw("</section>");
    html.finish()
}

/// The section for `/` and its fragment, read from `state` and the history under `home`. A missing or unreadable
/// history leaves the `Doing` cells empty; an unavailable Git origin or draft state leaves the plain PR label.
pub(crate) async fn block(home: &Home, state: &State) -> Markup {
    let pool = crate::pool::View::load(home).await;
    block_with_pool(home, state, &pool).await
}

/// The same section sharing an already loaded snapshot with the main page's Pool block.
pub(crate) async fn block_with_pool(home: &Home, state: &State, pool: &crate::pool::View) -> Markup {
    let open: Vec<&Team> = state.teams().iter().filter(|team| !is_closed(team)).collect();
    let teams: Vec<TeamId> = open.iter().map(|team| team.id().clone()).collect();
    let worker_teams = teams.clone();
    let path = home.history_file();
    // SQLite is read off the async runtime. The history is optional: when it cannot be read, the page shows the
    // tasks without their current call. The section refreshes every tick, so the reason goes to the debug log only:
    // a warning would repeat on every refresh for as long as the history stays unreadable.
    let rows = match tokio::task::spawn_blocking(move || read_rows(&path, &teams)).await {
        Ok(Ok(rows)) => rows,
        Ok(Err(error)) => {
            tracing::debug!(%error, "teams now: the history is unreadable, the current calls are left out");
            Vec::new()
        }
        Err(error) => {
            tracing::warn!(%error, "teams now: reading the history failed, the current calls are left out");
            Vec::new()
        }
    };
    let mut facts = Vec::new();
    for team in open {
        let has_pull = team.open_rounds().any(|round| pull(team, round).is_some());
        let repo = if has_pull { origin(home, team).await } else { None };
        let mut drafts = BTreeMap::new();
        for round in team.open_rounds().filter(|round| pull(team, round).is_some()) {
            drafts.insert(round.id().clone(), recorded_draft(home, round).await);
        }
        facts.push(TeamFacts { team, repo, drafts });
    }
    let workers = pool_runs::load(home, state, Scope::Teams(worker_teams)).await;
    render_with_records(&facts, &rows, &workers, machine_zone(), page_clock(), pool)
}

/// One team: its counts, its open rounds and its tasks, as three tables.
fn render_team(
    html: &mut Html,
    facts: &TeamFacts<'_>,
    rows: &[RunningRow],
    workers: &[WorkerTask],
    zone: Zone,
    now: Option<Timestamp>,
    pool: &crate::pool::View,
) {
    let team = facts.team;
    let summary = TeamSummary::described(team);
    html.raw("<div class=\"team-now\" data-team=\"")
        .attr(team.id().as_str())
        .raw("\">");
    render_counts(html, team, &summary);
    render_rounds(html, facts, zone, now);
    render_tasks(html, team, &summary, rows);
    for task in workers
        .iter()
        .filter(|task| task.team == *team.id() && task.recent(now))
    {
        html.raw("<tr data-role=\"worker\">");
        pool_runs::identity(html, task, pool);
        html.raw("<td data-label=\"State\">");
        crate::state_word::state_word(html, task.status());
        html.raw("</td><td class=\"doing\"></td></tr>");
    }
    html.raw("</tbody></table></div>");
}

/// The first table: the team, its repository, its merge mode, its item counts and the task of its lead.
fn render_counts(html: &mut Html, team: &Team, summary: &TeamSummary) {
    html.raw("<table class=\"team-counts\"><thead><tr><th>Team</th><th>Repository</th><th>Autopilot</th><th>Pending</th><th>In progress</th><th>In review</th><th>Approved</th><th>Done</th><th>Task</th></tr></thead><tbody><tr><td>");
    link(html, &format!("/team/{}", team.id()), team.id().as_str());
    html.raw("</td><td>").text(&team.repo().to_string());
    let autopilot = if summary.merge == agent_core::state::MergeMode::Autopilot {
        "ON"
    } else {
        "OFF"
    };
    html.raw("</td><td>").text(autopilot).raw("</td>");
    for count in [
        summary.items.pending,
        summary.items.in_progress,
        summary.items.in_review,
        summary.items.approved,
        summary.items.done,
    ] {
        html.raw("<td class=\"num\">").text(&count.to_string()).raw("</td>");
    }
    html.raw("<td>");
    if let (Some(lead), Some(short)) = (summary.members.first(), summary.short_desc.as_deref()) {
        link(html, &format!("/task/{}", lead.task), short);
    }
    html.raw("</td></tr></tbody></table>");
}

/// The second table: the open rounds, oldest first, or one line saying there is none.
fn render_rounds(html: &mut Html, facts: &TeamFacts<'_>, zone: Zone, now: Option<Timestamp>) {
    let team = facts.team;
    let mut rounds: Vec<&Round> = team.open_rounds().collect();
    rounds.sort_by_key(|round| (round.opened_at(), round.id().clone()));
    html.raw("<table class=\"team-rounds\"><thead><tr><th>Round</th><th>Item</th><th>State</th><th>Pull request</th><th>Started</th></tr></thead><tbody>");
    if rounds.is_empty() {
        html.raw("<tr><td colspan=\"5\">no open round</td></tr>");
    }
    for round in rounds {
        html.raw("<tr><td>");
        link(html, &format!("/round/{}", round.id()), round.id().as_str());
        html.raw("</td><td>");
        match round.item() {
            Some(item) => {
                html.text(&format!("item {item}"));
            }
            None => {
                html.text("whole task list");
            }
        }
        html.raw("</td><td>open</td><td>");
        render_pull(html, facts, round);
        html.raw("</td><td>")
            .text(&shown(zone, round.opened_at(), now))
            .raw("</td></tr>");
    }
    html.raw("</tbody></table>");
}

/// The pull request cell of a round: its number, `(draft)` for a draft, and the status of its item.
fn render_pull(html: &mut Html, facts: &TeamFacts<'_>, round: &Round) {
    let Some(pr) = pull(facts.team, round) else {
        html.text("only local");
        return;
    };
    let label = format!("PR #{}", pr.number);
    match &facts.repo {
        Some(repo) => link(html, &format!("https://github.com/{repo}/pull/{}", pr.number), &label),
        None => {
            html.text(&label);
        }
    }
    if facts.drafts.get(round.id()) == Some(&DraftPull::Open) {
        html.text(" (draft)");
    }
    if let Some(word) = item_word(facts.team, round) {
        html.text(", ").text(&word);
    }
}

/// The status of the round's item in words, `fixing` while a fix pass runs.
fn item_word(team: &Team, round: &Round) -> Option<String> {
    let progress = team.item(round.item()?)?;
    Some(match progress.phase() {
        ItemPhase::Fixing { .. } => "fixing".to_owned(),
        ItemPhase::Pending
        | ItemPhase::InProgress { .. }
        | ItemPhase::InReview { .. }
        | ItemPhase::Approved { .. }
        | ItemPhase::Done { .. } => progress.status().as_str().replace('_', " "),
    })
}

/// The third table: every member of the team, running tasks first, then by the end of their last run, newest first;
/// each row with its role, agent, status and current call. The caller appends pool rows and closes the table.
fn render_tasks(html: &mut Html, team: &Team, summary: &TeamSummary, rows: &[RunningRow]) {
    html.raw("<table class=\"team-tasks\"><thead><tr><th>Task</th><th>Role</th><th>Agent</th><th>Status</th><th>Doing</th></tr></thead><tbody>");
    let mut members: Vec<&MemberSummary> = summary.members.iter().collect();
    members.sort_by_cached_key(|member| task_order(member.status, &runs_of(team, &member.task)));
    for member in members {
        render_task(html, member, rows);
    }
}

/// The run times of the task `task` of `team`, oldest first; none when no member of the team has it.
fn runs_of(team: &Team, task: &TaskId) -> Vec<RunTimes> {
    let member = team
        .crew()
        .roster()
        .into_iter()
        .map(|(_, member)| member)
        .chain(team.reviewers())
        .find(|member| member.task() == task);
    member.map_or_else(Vec::new, |member| RunTimes::of_runs(member.runs()))
}

/// One task row. Only a running task shows its current call: its run's newest tool call, or `starting`.
fn render_task(html: &mut Html, member: &MemberSummary, rows: &[RunningRow]) {
    let task = member.task.to_string();
    html.raw("<tr data-role=\"").attr(member.role.as_str()).raw("\"><td>");
    link(html, &format!("/task/{task}"), &task);
    html.raw("</td><td>").text(member.role.as_str()).raw("</td><td>");
    let agent = member.agent.agent_name().to_string();
    link(html, &format!("/model/{agent}"), &agent);
    html.raw("</td><td>");
    state_word(html, member.status.as_str());
    if let Some(idle) = member.idle {
        html.raw(" <span class=\"why\">(").text(idle.text()).raw(")</span>");
    }
    html.raw("</td>");
    // Only a running task has a current call; without a row (no history) the cell stays empty.
    let run = rows
        .iter()
        .find(|row| row.start.task == member.task)
        .filter(|_| member.status == TaskStatus::Running);
    match run {
        Some(row) => render_doing(html, row),
        None => {
            html.raw("<td class=\"doing\"></td>");
        }
    }
    html.raw("</tr>");
}

/// The `Doing` cell of a running task: its newest call cut to [`CUT_TO`] characters, the whole call in `title`.
fn render_doing(html: &mut Html, row: &RunningRow) {
    let Some(doing) = &row.doing else {
        html.raw("<td class=\"doing\"><span data-doing>")
            .text(STARTING)
            .raw("</span></td>");
        return;
    };
    match &doing.what {
        What::Command(whole) => {
            html.raw("<td class=\"doing\" title=\"")
                .attr(whole)
                .raw("\"><code class=\"command\">");
            html.text(&cut(whole));
            html.raw("</code></td>");
        }
        What::Other(whole) => {
            html.raw("<td class=\"doing\" title=\"")
                .attr(whole)
                .raw("\"><span data-doing>");
            html.text(&cut(whole));
            html.raw("</span></td>");
        }
    }
}

/// The text cut to [`CUT_TO`] characters: a longer one keeps its first 49 characters and `…`.
fn cut(text: &str) -> String {
    if text.chars().count() <= CUT_TO {
        return text.to_owned();
    }
    let mut shown: String = text.chars().take(CUT_TO - 1).collect();
    shown.push('…');
    shown
}

/// A link whose text and address are escaped.
fn link(html: &mut Html, url: &str, text: &str) {
    html.raw("<a href=\"").attr(url).raw("\">").text(text).raw("</a>");
}
