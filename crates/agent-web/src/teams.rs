//! The pages of the teams: the list `/teams` and one team `/team/<id>`. Read-only; every value goes through the
//! escaping builder of this crate.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use agent_core::ids::{ItemId, RoundId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::local_time::Zone;
use agent_core::round_work::DraftPull;
use agent_core::state::{Completion, Member, Round, RoundLife, State, Team, Timestamp};
use agent_core::state::{ItemPhase, ItemProgress, PrNumber};
use agent_core::status::{ItemStatus, TaskStatus};
use agent_core::task_list::Item;

use crate::closed::is_closed;
use crate::current_teams::{newest_round, pull};
use crate::html::{Html, Markup};
use crate::state_word::state_word;
use crate::task_order::{RunTimes, task_order};
use crate::when::shown;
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
pub(crate) fn rank(status: TaskStatus) -> u8 {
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

/// The HTML of the teams list, built now: every team, active ones first and closed ones last.
#[cfg(test)]
pub(crate) fn teams_body(state: &State, zone: Zone) -> String {
    teams_body_at(state, zone, crate::clock::page_clock())
}

/// The HTML of the teams list at the moment `now`, as text.
#[cfg(test)]
pub(crate) fn teams_body_at(state: &State, zone: Zone, now: Option<Timestamp>) -> String {
    teams_markup(state, zone, now).into_string()
}

/// The HTML of the teams list at the moment `now`, which decides how the times are shown.
pub(crate) fn teams_markup(state: &State, zone: Zone, now: Option<Timestamp>) -> Markup {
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
        .raw("\"><td data-label=\"Team\"><a href=\"/team/")
        .attr(team.id().as_str())
        .raw("\">")
        .text(team.id().as_str())
        .raw("</a></td><td data-label=\"Repository\">")
        .text(team.repo().as_str())
        .raw("</td><td data-label=\"State\"><div><span data-team-state=\"")
        .raw(if closed { "closed\">closed" } else { "open\">open" })
        .raw("</span> ");
    activity(html, busiest(team));
    html.raw("</div></td><td data-label=\"Items\"><div>");
    item_counts(html, team);
    html.raw("</div></td><td data-label=\"Open round\">");
    match newest_round(team) {
        Some(round) => round_link(html, round.id().as_str()),
        None => {
            html.raw("none");
        }
    }
    html.raw("</td><td data-label=\"Members\"><div>");
    member_links(html, team);
    html.raw("</div></td><td data-label=\"Created\">")
        .text(&shown(zone, team.created_at(), now))
        .raw("</td></tr>");
}

/// Writes the state of a team as a badge: the status of its busiest member, or `no members`.
fn activity(html: &mut Html, status: Option<TaskStatus>) {
    match status {
        Some(status) => {
            html.raw("<span data-activity=\"").attr(status.as_str()).raw("\">");
            state_word(html, status.as_str());
            html.raw("</span>");
        }
        None => {
            html.raw("<span data-activity=\"none\">no members</span>");
        }
    }
}

/// Writes how many items of the task list are in each status; an item without progress is pending. Non-zero counts
/// link to the team's items table.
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
        if count > 0 {
            html.raw("<a href=\"/team/").attr(team.id().as_str()).raw("#items\">");
        }
        html.raw("<span data-count=\"").attr(status.as_str()).raw("\">");
        state_word(html, status.as_str());
        html.text(&format!(" {count}")).raw("</span>");
        if count > 0 {
            html.raw("</a>");
        }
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

/// The GitHub facts of the pull requests of `team`: the repository of its origin and which of its open rounds' pull
/// requests are drafts. Nothing is read when the team has no pull request; whatever cannot be read leaves the plain
/// label, as the dashboard block of the current teams does.
pub(crate) async fn pr_facts(home: &agent_runtime::store::Home, team: &Team) -> PrFacts {
    let in_a_round = team.rounds().iter().any(|round| pull(team, round).is_some());
    let in_an_item = team.task_list().list().items().any(|item| {
        team.item(item.id)
            .is_some_and(|progress| pull_request(progress.phase()).is_some())
    });
    if !in_a_round && !in_an_item {
        return PrFacts::default();
    }
    let repo = crate::current_teams::origin(home, team).await;
    let mut drafts = Vec::new();
    for round in team.open_rounds() {
        if let Some(pr) = pull(team, round)
            && crate::current_teams::recorded_draft(home, round).await == DraftPull::Open
        {
            drafts.push(pr.number);
        }
    }
    PrFacts::new(repo, drafts)
}

/// The HTML of one team at the moment `now`, with the GitHub facts of its pull requests, or `None` when the state has
/// no team with `id`.
#[cfg(test)]
pub(crate) fn team_body_with(
    state: &State,
    id: &TeamId,
    zone: Zone,
    now: Option<Timestamp>,
    facts: &PrFacts,
) -> Option<String> {
    team_body_with_plans(state, id, zone, now, facts, &BTreeMap::new()).map(Markup::into_string)
}

/// The first unfinished step from each person's task plan, read without the daemon's private cache.
pub(crate) async fn task_plans(home: &agent_runtime::store::Home, team: &Team) -> BTreeMap<TaskId, String> {
    let mut plans = BTreeMap::new();
    for member in team
        .crew()
        .roster()
        .into_iter()
        .map(|(_, member)| member)
        .chain(team.reviewers())
    {
        if let Some(step) = crate::current_teams::task_plan_step(home, team, member.task()).await {
            plans.insert(member.task().clone(), step);
        }
    }
    plans
}

/// One team's page with optional task plan steps alongside its people.
#[cfg(test)]
pub(crate) fn team_body_with_plans(
    state: &State,
    id: &TeamId,
    zone: Zone,
    now: Option<Timestamp>,
    facts: &PrFacts,
    task_plans: &BTreeMap<TaskId, String>,
) -> Option<Markup> {
    team_body_with_pool(state, id, zone, now, facts, task_plans, &Html::new().finish())
}

/// One team's page with an optional pool-worker table below its people.
#[cfg(test)]
pub(crate) fn team_body_with_pool(
    state: &State,
    id: &TeamId,
    zone: Zone,
    now: Option<Timestamp>,
    facts: &PrFacts,
    task_plans: &BTreeMap<TaskId, String>,
    pool: &Markup,
) -> Option<Markup> {
    let history = HistoryBlocks {
        pool: pool.clone(),
        worker_time: BTreeMap::new(),
    };
    team_body_with_history(state, id, zone, now, facts, task_plans, &history)
}

/// Optional history-backed blocks loaded once for a team page.
#[derive(Debug)]
pub(crate) struct HistoryBlocks {
    /// Pool-worker table displayed below the team's people.
    pub(crate) pool: Markup,
    /// Worker-time summaries of the team's open rounds.
    pub(crate) worker_time: BTreeMap<RoundId, String>,
}

/// One team's page with its pool-worker table and open rounds' worker time.
pub(crate) fn team_body_with_history(
    state: &State,
    id: &TeamId,
    zone: Zone,
    now: Option<Timestamp>,
    facts: &PrFacts,
    task_plans: &BTreeMap<TaskId, String>,
    history: &HistoryBlocks,
) -> Option<Markup> {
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
        .raw("</p><h2>People</h2><table id=\"crew\"><thead><tr><th>Name</th><th>Role</th><th>Task</th><th>Status</th><th>Plan</th></tr></thead><tbody>");
    let mut people: Vec<(Role, &Member)> = team.crew().roster();
    people.extend(
        team.reviewers()
            .iter()
            .map(|reviewer| (reviewer.role().unwrap_or(Role::Reviewer), reviewer)),
    );
    people.sort_by_cached_key(|(_, member)| task_order(member.status(), &RunTimes::of_runs(member.runs())));
    for (role, member) in people {
        crew_row(&mut html, role, member, task_plans.get(member.task()));
    }
    html.raw("</tbody></table>").trusted(&history.pool);
    html.raw("<h2>Items</h2><table id=\"items\"><thead><tr><th>Item</th><th>Title</th><th>Status</th><th>Plan</th><th>Pull request</th></tr></thead><tbody>");
    for item in team.task_list().list().items() {
        item_row(&mut html, item, team.item(item.id), team, facts);
    }
    html.raw("</tbody></table><h2>Rounds</h2><table id=\"round-list\"><thead><tr><th>Round</th><th>Item</th><th>State</th><th>Pull request</th><th>Opened</th></tr></thead><tbody>");
    for round in team.rounds() {
        round_row(
            &mut html,
            team,
            round,
            zone,
            now,
            facts,
            history.worker_time.get(round.id()).map(String::as_str),
        );
    }
    html.raw("</tbody></table></section>");
    Some(html.finish())
}

/// The HTML of one team at the moment `now` with plain pull request labels, or `None` when the state has no team with
/// `id`.
#[cfg(test)]
pub(crate) fn team_body_at(state: &State, id: &TeamId, zone: Zone, now: Option<Timestamp>) -> Option<String> {
    team_body_with(state, id, zone, now, &PrFacts::default())
}

/// The HTML of one team, built now, with plain pull request labels, or `None` when the state has no team with `id`.
#[cfg(test)]
pub(crate) fn team_body(state: &State, id: &TeamId, zone: Zone) -> Option<String> {
    team_body_at(state, id, zone, crate::clock::page_clock())
}

/// Writes one person of a team: its link to the model, its role, its task, its status and its optional first unfinished plan step.
fn crew_row(html: &mut Html, role: Role, member: &Member, step: Option<&String>) {
    let name = member.agent().name();
    html.raw("<tr data-member=\"")
        .attr(name)
        .raw("\" data-role=\"")
        .attr(role_label(role))
        .raw("\"><td data-label=\"Name\"><a href=\"/model/")
        .attr(name)
        .raw("\">")
        .text(name)
        .raw("</a></td><td data-label=\"Role\">")
        .text(role_label(role))
        .raw("</td><td data-label=\"Task\"><a href=\"/task/")
        .attr(member.task().as_str())
        .raw("\">")
        .text(member.task().as_str())
        .raw("</a></td><td data-label=\"Status\"><span data-activity=\"")
        .attr(member.status().as_str())
        .raw("\">");
    state_word(html, member.status().as_str());
    html.raw("</span></td><td data-label=\"Plan\">")
        .text(step.map_or("", String::as_str))
        .raw("</td></tr>");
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
        Role::Security => "security",
    }
}

/// Writes one item of the task list: its status, its plan and its pull request when it has one.
fn item_row(html: &mut Html, item: &Item, progress: Option<&ItemProgress>, team: &Team, facts: &PrFacts) {
    let id = item.id.to_string();
    let status = progress.map_or(ItemStatus::Pending, ItemProgress::status);
    html.raw("<tr id=\"item-")
        .attr(&id)
        .raw("\" data-item=\"")
        .attr(&id)
        .raw("\" data-status=\"")
        .attr(status.as_str())
        .raw("\"><td data-label=\"Item\">");
    if let Some(href) = item_href(team, item.id, progress) {
        html.raw("<a href=\"").attr(&href).raw("\">").text(&id).raw("</a>");
    } else {
        html.text(&id);
    }
    html.raw("</td><td data-label=\"Title\">")
        .text(&item.title)
        .raw("</td><td data-label=\"Status\">");
    state_word(html, status.as_str());
    html.raw("</td><td data-label=\"Plan\" class=\"plan\">")
        .text(&item.description)
        .raw("</td><td data-label=\"Pull request\">");
    if let Some(pr) = progress.and_then(|progress| pull_request(progress.phase())) {
        pull_request_label(html, pr.number, facts);
    }
    html.raw("</td></tr>");
}

/// The working member or worker's task takes precedence over the item's newest round.
fn item_href(team: &Team, item: ItemId, progress: Option<&ItemProgress>) -> Option<String> {
    let assignee = progress.and_then(|progress| match progress.phase() {
        ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => Some(assignee),
        ItemPhase::Pending | ItemPhase::InReview { .. } | ItemPhase::Approved { .. } | ItemPhase::Done { .. } => None,
    });
    if let Some(assignee) = assignee
        && let Some((_, member)) = team.crew().roster().into_iter().find(|(role, member)| {
            let eligible = match role {
                Role::Member | Role::Worker => true,
                Role::Solo | Role::Coordinator | Role::Reviewer | Role::Investigator | Role::Security => false,
            };
            eligible && member.agent().name() == assignee.as_str()
        })
    {
        return Some(format!("/task/{}", member.task()));
    }
    team.rounds()
        .iter()
        .filter(|round| round.item() == Some(item))
        .max_by_key(|round| (round.opened_at(), round.id()))
        .map(|round| format!("/round/{}", round.id()))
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

/// Writes `PR #<n>`: a link to the pull request on GitHub when the repository is known, plain text otherwise, and
/// `(draft)` after it when the history says the pull request is a draft.
fn pull_request_label(html: &mut Html, number: PrNumber, facts: &PrFacts) {
    let label = format!("PR #{number}");
    html.raw("<span>");
    match &facts.repo {
        Some(repo) => {
            html.raw("<a href=\"")
                .attr(&format!("https://github.com/{repo}/pull/{number}"))
                .raw("\">")
                .text(&label)
                .raw("</a>");
        }
        None => {
            html.text(&label);
        }
    }
    if facts.drafts.contains(&number) {
        html.raw(" (draft)");
    }
    html.raw("</span>");
}

/// Writes one round of a team: its link, its item, its state, its pull request and when it was opened.
fn round_row(
    html: &mut Html,
    team: &Team,
    round: &Round,
    zone: Zone,
    now: Option<Timestamp>,
    facts: &PrFacts,
    worker_time: Option<&str>,
) {
    html.raw("<tr data-round=\"")
        .attr(round.id().as_str())
        .raw("\"><td data-label=\"Round\">");
    round_link(html, round.id().as_str());
    if let Some(text) = worker_time {
        html.raw("<p>").text(text).raw("</p>");
    }
    html.raw("</td><td data-label=\"Item\">");
    match round.item() {
        Some(item) => {
            html.text(&item.to_string());
        }
        None => {
            html.raw("whole list");
        }
    }
    html.raw("</td><td data-label=\"State\">");
    match round.life() {
        RoundLife::Open => {
            html.raw("open");
        }
        RoundLife::Closed { how, .. } => {
            html.raw("closed, ").text(how.as_str());
        }
    }
    html.raw("</td><td data-label=\"Pull request\">");
    // The pull request of the round: its delivery, a split part's, or the one its item carries, as `agent log --round`
    // resolves it.
    match pull(team, round) {
        Some(pr) => pull_request_label(html, pr.number, facts),
        None => {
            html.raw("local only");
        }
    }
    html.raw("</td><td data-label=\"Opened\">")
        .text(&shown(zone, round.opened_at(), now))
        .raw("</td></tr>");
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "teams/security/tests.rs"]
mod security_tests;
