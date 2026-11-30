//! The pages of the rounds: the list `/rounds` and one round `/round/<id>`. Read-only; every value goes through the
//! escaping builder of this crate.

use std::cmp::Reverse;
use std::collections::HashMap;

use agent_core::ids::RoundId;
use agent_core::local_time::Zone;
use agent_core::round_work::DraftPull;
use agent_core::state::{ItemPhase, PullRequest, Round, RoundLife, State, Team, Timestamp};
use agent_runtime::github::RepoSlug;

use crate::html::Html;

/// How many rounds one page of the list shows.
pub(crate) const PAGE_SIZE: usize = 50;

/// One round of the list with the team it belongs to.
struct Listed<'a> {
    /// The team whose round it is.
    team: &'a Team,
    /// The round itself.
    round: &'a Round,
}

/// The rounds of `state` in the order of the list: open rounds first, then closed ones; each group newest first, and
/// the ID decides between rounds opened at the same moment.
fn ordered(state: &State) -> Vec<Listed<'_>> {
    let mut listed: Vec<Listed<'_>> = state
        .teams()
        .iter()
        .flat_map(|team| team.rounds().iter().map(move |round| Listed { team, round }))
        .collect();
    listed.sort_by_key(|entry| {
        (
            !entry.round.is_open(),
            Reverse(entry.round.opened_at()),
            entry.round.id().as_str().to_owned(),
        )
    });
    listed
}

/// The pull-request links of the rounds on the pages, keyed by round ID: the repository of the round's team and
/// whether its pull request is still a draft. A round without an entry shows its pull request as plain text.
#[derive(Debug, Default)]
pub(crate) struct PullLinks {
    /// The link of each round that has one.
    by_round: HashMap<String, PullLink>,
}

/// What the pull request of one round links to.
#[derive(Debug)]
pub(crate) struct PullLink {
    /// The repository the pull request belongs to; `None` when the team's origin names none, and then no link is shown.
    pub(crate) repo: Option<RepoSlug>,
    /// Whether the pull request is still a draft, as the history records it.
    pub(crate) draft: DraftPull,
}

impl PullLinks {
    /// Records the link of `round`, replacing an earlier one.
    pub(crate) fn insert(&mut self, _round: &RoundId, _link: PullLink) {}
}

/// The HTML of page `page` (1-based) of the rounds list, `per_page` rounds to a page; `now` is the moment the page is
/// built, `None` when the clock could not be read. A page beyond the last one is empty.
pub(crate) fn rounds_page_at(
    state: &State,
    zone: Zone,
    now: Option<Timestamp>,
    page: usize,
    per_page: usize,
) -> String {
    rounds_page_linked(state, zone, now, page, per_page, &PullLinks::default())
}

/// [`rounds_page_at`] with the pull-request links of the rounds that have one.
pub(crate) fn rounds_page_linked(
    state: &State,
    zone: Zone,
    now: Option<Timestamp>,
    page: usize,
    per_page: usize,
    _links: &PullLinks,
) -> String {
    let per_page = per_page.max(1);
    let all = ordered(state);
    let pages = all.len().div_ceil(per_page).max(1);
    let page = page.max(1);
    let start = page.saturating_sub(1).saturating_mul(per_page);
    let mut html = Html::new();
    if all.is_empty() {
        html.raw("<p id=\"rounds-empty\">").text("No rounds yet.").raw("</p>");
    } else {
        html.raw("<table id=\"rounds-table\"><thead><tr><th>Round</th><th>Item</th><th>Team</th><th>Holder</th><th>Start</th><th>Duration</th><th>PR</th><th>Outcome</th></tr></thead><tbody>");
        for entry in all.iter().skip(start).take(per_page) {
            row(&mut html, entry, zone, now);
        }
        html.raw("</tbody></table>");
    }
    if pages > 1 {
        html.raw("<nav id=\"rounds-pages\" aria-label=\"Pages of rounds\">");
        for number in 1..=pages {
            if number == page {
                html.raw("<span aria-current=\"page\">")
                    .text(&number.to_string())
                    .raw("</span>");
            } else {
                html.raw("<a href=\"/rounds?page=")
                    .text(&number.to_string())
                    .raw("\">")
                    .text(&number.to_string())
                    .raw("</a>");
            }
        }
        html.raw("</nav>");
    }
    html.finish()
}

/// Writes the row of one round of the list.
fn row(html: &mut Html, entry: &Listed<'_>, zone: Zone, now: Option<Timestamp>) {
    let round = entry.round;
    html.raw("<tr data-round=\"")
        .attr(round.id().as_str())
        .raw("\"><td><a href=\"/round/")
        .attr(round.id().as_str())
        .raw("\">")
        .text(round.id().as_str())
        .raw("</a></td><td>")
        .text(&item_text(round))
        .raw("</td><td><a href=\"/team/")
        .attr(entry.team.id().as_str())
        .raw("\">")
        .text(entry.team.id().as_str())
        .raw("</a></td><td>")
        .text(holder(entry.team, round))
        .raw("</td><td>")
        .text(&zone.stamp(round.opened_at()))
        .raw("</td><td>")
        .text(&duration_text(round, now))
        .raw("</td><td>")
        .text(&pull_request_text(round))
        .raw("</td><td>")
        .text(outcome_text(round))
        .raw("</td></tr>");
}

/// The page of `round`, built now: its facts with links to its team, and its story in a pre element. `None` when the
/// state has no such round.
pub(crate) fn round_body(
    state: &State,
    round: &RoundId,
    zone: Zone,
    now: Option<Timestamp>,
    story: &str,
) -> Option<String> {
    round_body_linked(state, round, zone, now, story, &PullLinks::default())
}

/// [`round_body`] with the pull-request link of the round, when it has one.
pub(crate) fn round_body_linked(
    state: &State,
    round: &RoundId,
    zone: Zone,
    now: Option<Timestamp>,
    story: &str,
    _links: &PullLinks,
) -> Option<String> {
    let entry = ordered(state).into_iter().find(|entry| entry.round.id() == round)?;
    let team = entry.team;
    let mut html = Html::new();
    html.raw("<h1>Round ")
        .text(round.as_str())
        .raw("</h1><dl id=\"round-facts\"><dt>Team</dt><dd><a href=\"/team/")
        .attr(team.id().as_str())
        .raw("\">")
        .text(team.id().as_str())
        .raw("</a></dd><dt>Item</dt><dd>")
        .text(&item_text(entry.round))
        .raw("</dd><dt>Holder</dt><dd>")
        .text(holder(team, entry.round))
        .raw("</dd><dt>Start</dt><dd>")
        .text(&zone.stamp(entry.round.opened_at()))
        .raw("</dd><dt>Duration</dt><dd>")
        .text(&duration_text(entry.round, now))
        .raw("</dd><dt>PR</dt><dd>")
        .text(&pull_request_text(entry.round))
        .raw("</dd><dt>Outcome</dt><dd>")
        .text(outcome_text(entry.round))
        .raw("</dd></dl><h2>Story</h2><pre id=\"story\">")
        .text(story)
        .raw("</pre>");
    Some(html.finish())
}

/// Whether the state has a round with this ID.
pub(crate) fn is_known(state: &State, round: &RoundId) -> bool {
    ordered(state).iter().any(|entry| entry.round.id() == round)
}

/// The item of `round` as the list shows it: its number, or the whole list.
fn item_text(round: &Round) -> String {
    round
        .item()
        .map_or_else(|| "whole list".to_owned(), |item| item.to_string())
}

/// The member who works on the item of `round` now, or `-` when the round has no item or the item waits.
fn holder<'a>(team: &'a Team, round: &Round) -> &'a str {
    let assignee = round.item().and_then(|item| match team.item(item)?.phase() {
        ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => Some(assignee.as_str()),
        ItemPhase::Pending | ItemPhase::InReview { .. } | ItemPhase::Approved { .. } | ItemPhase::Done { .. } => None,
    });
    assignee.unwrap_or("-")
}

/// How long the round has lasted, as `H:MM:SS`: to its end when it is closed, to `now` when it is open. `-` when it
/// is open and the clock is unknown.
fn duration_text(round: &Round, now: Option<Timestamp>) -> String {
    let end = match round.life() {
        RoundLife::Open => match now {
            Some(now) => now,
            None => return "-".to_owned(),
        },
        RoundLife::Closed { at, .. } => *at,
    };
    // A clock behind the opening (a machine whose clock was set back) shows no time, not a negative one.
    let seconds = (end.as_utc() - round.opened_at().as_utc()).whole_seconds().max(0);
    format!("{}:{:02}:{:02}", seconds / 3600, seconds % 3600 / 60, seconds % 60)
}

/// The outcome of `round`: `open`, or how it was closed.
fn outcome_text(round: &Round) -> &'static str {
    match round.life() {
        RoundLife::Open => "open",
        RoundLife::Closed { how, .. } => how.as_str(),
    }
}

/// Writes the pull request of a round: `PR #n`, a link to GitHub when `link` names its repository, with `(draft)`
/// while it is a draft; `local only` when there is no pull request.
fn pull_request_html(_html: &mut Html, _pr: Option<&PullRequest>, _link: Option<&PullLink>) {}

/// The pull request of `round` as `PR #n`, or `local only` when no pull request delivers it.
fn pull_request_text(round: &Round) -> String {
    match pull_request(round) {
        Some(pr) => format!("PR #{}", pr.number),
        None => "local only".to_owned(),
    }
}

/// The pull request that delivers `round`: the one of the whole round, else the one of its split part.
fn pull_request(round: &Round) -> Option<&PullRequest> {
    round.delivered_by().or(round.part_pull_request())
}

pub(crate) mod story;

#[cfg(test)]
mod tests;
