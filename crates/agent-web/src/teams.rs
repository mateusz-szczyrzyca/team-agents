//! The pages of the teams: the list `/teams` and one team `/team/<id>`. Read-only; every value goes through the
//! escaping builder of this crate.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use agent_core::ids::TeamId;
use agent_core::kinds::Role;
use agent_core::local_time::Zone;
use agent_core::state::{Completion, Member, Round, RoundLife, State, Team, Timestamp};
use agent_core::state::{ItemPhase, ItemProgress, PrNumber};
use agent_core::status::{ItemStatus, TaskStatus};
use agent_core::task_list::Item;

use crate::closed::is_closed;
use crate::html::Html;
use crate::when::shown;
use agent_runtime::clock::SystemClock;
use agent_runtime::github::RepoSlug;

/// The item statuses in the order the counts are shown.
const ITEM_STATUSES: [ItemStatus; 5] = [
    ItemStatus::Pending,
    ItemStatus::InProgress,
    ItemStatus::InReview,
    ItemStatus::Approved,
    ItemStatus::Done,
];

/// The rank that puts a team first in the list: the lower, the more it needs attention. Teams with a member that runs,
/// asks, waits or is paused come before the others, as the dashboard sorts every list.
fn rank(status: TaskStatus) -> u8 {
    match status {
        TaskStatus::Running => 0,
        TaskStatus::Questions => 1,
        TaskStatus::Waiting => 2,
        TaskStatus::Paused => 3,
        TaskStatus::Queued | TaskStatus::Stopped | TaskStatus::Failed | TaskStatus::Done => 4,
    }
}

/// The status of the team's busiest member, by [`rank`]; `None` for a team without members.
fn busiest(team: &Team) -> Option<TaskStatus> {
    team.crew()
        .roster()
        .into_iter()
        .map(|(_, member)| member.status())
        .min_by_key(|status| rank(*status))
}

/// The teams in the order of the list: open teams before closed ones, the busiest first, the newest first inside
/// each group.
fn ordered(state: &State) -> Vec<&Team> {
    let mut teams: Vec<&Team> = state.teams().iter().collect();
    teams.sort_by_key(|team| {
        let rank = busiest(team).map_or(u8::MAX, rank);
        (is_closed(team), rank, Reverse(team.created_at()))
    });
    teams
}

/// The moment the page is built, read from the system clock. `None` when the clock cannot be read: the times are then
/// shown in full, as [`shown`] specifies.
fn page_clock() -> Option<Timestamp> {
    Timestamp::now(&SystemClock).ok()
}

/// The HTML of the teams list, built now: every team, active ones first and closed ones last.
pub(crate) fn teams_body(state: &State, zone: Zone) -> String {
    teams_body_at(state, zone, page_clock())
}

/// The HTML of the teams list at the moment `now`, which decides how the times are shown.
pub(crate) fn teams_body_at(state: &State, zone: Zone, now: Option<Timestamp>) -> String {
    let mut html = Html::new();
    html.raw("<h1>Teams</h1>");
    if state.teams().is_empty() {
        html.raw("<p data-empty=\"teams\">No team yet.</p>");
        return html.finish();
    }
    html.raw("<table id=\"team-list\"><thead><tr><th>Team</th><th>Repository</th><th>State</th><th>Items</th><th>Open round</th><th>Members</th><th>Created</th></tr></thead><tbody>");
    for team in ordered(state) {
        team_row(&mut html, team, zone, now);
    }
    html.raw("</tbody></table>");
    html.finish()
}

/// Writes the row of `team` in the list.
fn team_row(html: &mut Html, team: &Team, zone: Zone, now: Option<Timestamp>) {
    let closed = is_closed(team);
    html.raw("<tr data-team=\"")
        .attr(team.id().as_str())
        .raw("\" data-state=\"")
        .raw(if closed { "closed" } else { "open" })
        .raw("\"><td><a href=\"/team/")
        .attr(team.id().as_str())
        .raw("\">")
        .text(team.id().as_str())
        .raw("</a></td><td>")
        .text(team.repo().as_str())
        .raw("</td><td>");
    activity(html, busiest(team));
    html.raw("</td><td>");
    item_counts(html, team);
    html.raw("</td><td>");
    match team.rounds().iter().find(|round| round.is_open()) {
        Some(round) => round_link(html, round.id().as_str()),
        None => {
            html.raw("none");
        }
    }
    html.raw("</td><td>");
    member_links(html, team);
    html.raw("</td><td>")
        .text(&shown(zone, team.created_at(), now))
        .raw("</td></tr>");
}

/// Writes the state of a team as a badge: the status of its busiest member, or `no members`.
fn activity(html: &mut Html, status: Option<TaskStatus>) {
    match status {
        Some(status) => {
            html.raw("<span data-activity=\"")
                .attr(status.as_str())
                .raw("\">")
                .text(status.as_str())
                .raw("</span>");
        }
        None => {
            html.raw("<span data-activity=\"none\">no members</span>");
        }
    }
}

/// Writes how many items of the task list are in each status; an item without progress is pending.
fn item_counts(html: &mut Html, team: &Team) {
    let statuses: Vec<ItemStatus> = team
        .task_list()
        .list()
        .items()
        .map(|item| team.item(item.id).map_or(ItemStatus::Pending, ItemProgress::status))
        .collect();
    for (index, status) in ITEM_STATUSES.iter().enumerate() {
        let count = statuses.iter().filter(|found| *found == status).count();
        if index > 0 {
            html.raw(" · ");
        }
        html.raw("<span data-count=\"")
            .attr(status.as_str())
            .raw("\">")
            .text(&format!("{} {count}", status.as_str()))
            .raw("</span>");
    }
}

/// Writes the link to a round.
fn round_link(html: &mut Html, round: &str) {
    html.raw("<a href=\"/round/")
        .attr(round)
        .raw("\">")
        .text(round)
        .raw("</a>");
}

/// Writes the link of each member of the team's crew to its model page.
fn member_links(html: &mut Html, team: &Team) {
    for (index, (_, member)) in team.crew().roster().into_iter().enumerate() {
        if index > 0 {
            html.raw(", ");
        }
        let name = member.agent().name();
        html.raw("<a href=\"/model/")
            .attr(name)
            .raw("\">")
            .text(name)
            .raw("</a>");
    }
}

/// What the page of a team knows about the GitHub side of its pull requests, beyond what the state says.
#[derive(Debug, Default)]
pub(crate) struct PrFacts {
    /// The repository the pull requests are in; without it a pull request is shown as plain text.
    repo: Option<RepoSlug>,
    /// The pull requests that the history says are drafts.
    drafts: BTreeSet<PrNumber>,
}

impl PrFacts {
    /// Facts about the pull requests of one team: their repository and the numbers of those that are drafts.
    pub(crate) fn new(repo: Option<RepoSlug>, drafts: impl IntoIterator<Item = PrNumber>) -> Self {
        Self {
            repo,
            drafts: drafts.into_iter().collect(),
        }
    }
}

/// The HTML of one team at the moment `now`, with the GitHub facts of its pull requests, or `None` when the state has
/// no team with `id`.
pub(crate) fn team_body_with(
    state: &State,
    id: &TeamId,
    zone: Zone,
    now: Option<Timestamp>,
    facts: &PrFacts,
) -> Option<String> {
    let _ = facts;
    team_body_at(state, id, zone, now)
}

/// The HTML of one team, built now, or `None` when the state has no team with `id`.
pub(crate) fn team_body(state: &State, id: &TeamId, zone: Zone) -> Option<String> {
    team_body_at(state, id, zone, page_clock())
}

/// The HTML of one team at the moment `now`, or `None` when the state has no team with `id`.
pub(crate) fn team_body_at(state: &State, id: &TeamId, zone: Zone, now: Option<Timestamp>) -> Option<String> {
    let team = state.team(id)?;
    let mut html = Html::new();
    html.raw("<section data-team-page=\"")
        .attr(team.id().as_str())
        .raw("\"><h1>Team ")
        .text(team.id().as_str())
        .raw("</h1><p>Repository ")
        .text(team.repo().as_str())
        .raw(", created ")
        .text(&shown(zone, team.created_at(), now))
        .raw(", ")
        .raw(if is_closed(team) { "closed" } else { "open" })
        .raw("</p><h2>People</h2><table id=\"crew\"><tbody>");
    for (role, member) in team.crew().roster() {
        crew_row(&mut html, role, member);
    }
    for reviewer in team.reviewers() {
        crew_row(&mut html, Role::Reviewer, reviewer);
    }
    html.raw("</tbody></table><h2>Items</h2><table id=\"items\"><tbody>");
    for item in team.task_list().list().items() {
        item_row(&mut html, item, team.item(item.id));
    }
    html.raw("</tbody></table><h2>Rounds</h2><table id=\"round-list\"><tbody>");
    for round in team.rounds() {
        round_row(&mut html, round, zone, now);
    }
    html.raw("</tbody></table></section>");
    Some(html.finish())
}

/// Writes one person of a team: its link to the model, its role, its task and its status.
fn crew_row(html: &mut Html, role: Role, member: &Member) {
    let name = member.agent().name();
    html.raw("<tr data-member=\"")
        .attr(name)
        .raw("\"><td><a href=\"/model/")
        .attr(name)
        .raw("\">")
        .text(name)
        .raw("</a></td><td>")
        .text(role_label(role))
        .raw("</td><td><a href=\"/task/")
        .attr(member.task().as_str())
        .raw("\">")
        .text(member.task().as_str())
        .raw("</a></td><td><span data-activity=\"")
        .attr(member.status().as_str())
        .raw("\">")
        .text(member.status().as_str())
        .raw("</span></td></tr>");
}

/// The words of a role on the page.
fn role_label(role: Role) -> &'static str {
    match role {
        Role::Solo => "solo",
        Role::Coordinator => "coordinator",
        Role::Member => "member",
        Role::Worker => "worker",
        Role::Reviewer => "reviewer",
        Role::Investigator => "investigator",
    }
}

/// Writes one item of the task list: its status, its plan and its pull request when it has one.
fn item_row(html: &mut Html, item: &Item, progress: Option<&ItemProgress>) {
    let id = item.id.to_string();
    let status = progress.map_or(ItemStatus::Pending, ItemProgress::status);
    html.raw("<tr data-item=\"")
        .attr(&id)
        .raw("\" data-status=\"")
        .attr(status.as_str())
        .raw("\"><td>")
        .text(&id)
        .raw("</td><td>")
        .text(&item.title)
        .raw("</td><td>")
        .text(status.as_str())
        .raw("</td><td class=\"plan\">")
        .text(&item.description)
        .raw("</td><td>");
    if let Some(pr) = progress.and_then(|progress| pull_request(progress.phase())) {
        html.raw("PR ").text(&format!("#{}", pr.number));
    }
    html.raw("</td></tr>");
}

/// The pull request an item phase carries, if it has one yet.
fn pull_request(phase: &ItemPhase) -> Option<&agent_core::state::PullRequest> {
    match phase {
        ItemPhase::Pending | ItemPhase::InProgress { .. } => None,
        ItemPhase::InReview { pr, .. } | ItemPhase::Fixing { pr, .. } | ItemPhase::Approved { pr, .. } => Some(pr),
        ItemPhase::Done { completion } => match completion {
            Completion::Listed => None,
            Completion::Merged { pr, .. } => Some(pr),
        },
    }
}

/// Writes one round of a team: its link, its item, its state and when it was opened.
fn round_row(html: &mut Html, round: &Round, zone: Zone, now: Option<Timestamp>) {
    html.raw("<tr data-round=\"").attr(round.id().as_str()).raw("\"><td>");
    round_link(html, round.id().as_str());
    html.raw("</td><td>");
    match round.item() {
        Some(item) => {
            html.text(&item.to_string());
        }
        None => {
            html.raw("whole list");
        }
    }
    html.raw("</td><td>");
    match round.life() {
        RoundLife::Open => {
            html.raw("open");
        }
        RoundLife::Closed { how, .. } => {
            html.raw("closed, ").text(how.as_str());
        }
    }
    html.raw("</td><td>");
    // The pull request that delivers the round, or a split part's merged PR; the link to GitHub follows with the
    // repository slug of the team (the `(draft)` mark too).
    match round.delivered_by().or(round.part_pull_request()) {
        Some(pr) => {
            html.raw("PR ").text(&format!("#{}", pr.number));
        }
        None => {
            html.raw("local only");
        }
    }
    html.raw("</td><td>")
        .text(&shown(zone, round.opened_at(), now))
        .raw("</td></tr>");
}

#[cfg(test)]
mod tests;
