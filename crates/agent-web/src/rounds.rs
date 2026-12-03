//! The pages of the rounds: the list `/rounds` and one round `/round/<id>`. Read-only; every value goes through the
//! escaping builder of this crate.

use std::cmp::Reverse;
use std::collections::HashMap;

use agent_core::ids::RoundId;
use agent_core::local_time::Zone;
use agent_core::round_work::DraftPull;
use agent_core::state::{ItemPhase, PullRequest, Round, RoundEnd, RoundLife, State, Team, Timestamp};
use agent_runtime::github::RepoSlug;
use agent_runtime::store::Home;

use crate::current_teams::{origin, recorded_draft};

use crate::html::{Html, Markup};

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
    pub(crate) fn insert(&mut self, round: &RoundId, link: PullLink) {
        self.by_round.insert(round.as_str().to_owned(), link);
    }

    /// The link of `round`; `None` when the round has no pull request or its link was not looked up.
    pub(crate) fn get(&self, round: &RoundId) -> Option<&PullLink> {
        self.by_round.get(round.as_str())
    }
}

/// The HTML of page `page` (1-based) of the rounds list, `per_page` rounds to a page; `now` is the moment the page is
/// built, `None` when the clock could not be read. A page beyond the last one is empty. Only the unit tests render the
/// list without links; the pages use [`rounds_page_linked`].
#[cfg(test)]
pub(crate) fn rounds_page_at(
    state: &State,
    zone: Zone,
    now: Option<Timestamp>,
    page: usize,
    per_page: usize,
) -> Markup {
    rounds_page_linked(state, zone, now, page, per_page, &PullLinks::default())
}

/// The rounds list with the pull-request links of the rounds that have one.
pub(crate) fn rounds_page_linked(
    state: &State,
    zone: Zone,
    now: Option<Timestamp>,
    page: usize,
    per_page: usize,
    links: &PullLinks,
) -> Markup {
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
            row(&mut html, entry, zone, now, links);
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
fn row(html: &mut Html, entry: &Listed<'_>, zone: Zone, now: Option<Timestamp>, links: &PullLinks) {
    let round = entry.round;
    html.raw("<tr data-round=\"")
        .attr(round.id().as_str())
        .raw("\"><td data-label=\"Round\"><a href=\"/round/")
        .attr(round.id().as_str())
        .raw("\">")
        .text(round.id().as_str())
        .raw("</a></td><td data-label=\"Item\">")
        .text(&item_text(round))
        .raw("</td><td data-label=\"Team\"><a href=\"/team/")
        .attr(entry.team.id().as_str())
        .raw("\">")
        .text(entry.team.id().as_str())
        .raw("</a></td><td data-label=\"Holder\">")
        .text(holder(entry.team, round))
        .raw("</td><td data-label=\"Start\">")
        .text(&zone.stamp(round.opened_at()))
        .raw("</td><td data-label=\"Duration\">")
        .text(&duration_text(round, now))
        .raw("</td><td data-label=\"PR\">");
    pull_request_html(html, pull_request(round), links.get(round.id()));
    html.raw("</td><td data-label=\"Outcome\">");
    outcome_html(html, round, links.get(round.id()));
    html.raw("</td></tr>");
}

/// The page of `round` with the pull-request link of the round, when it has one.
pub(crate) fn round_body_linked(
    state: &State,
    round: &RoundId,
    zone: Zone,
    now: Option<Timestamp>,
    story: &str,
    links: &PullLinks,
) -> Option<Markup> {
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
        .raw("</dd><dt>PR</dt><dd>");
    pull_request_html(&mut html, pull_request(entry.round), links.get(entry.round.id()));
    html.raw("</dd><dt>Outcome</dt><dd>");
    outcome_html(&mut html, entry.round, links.get(entry.round.id()));
    html.raw("</dd></dl><h2>Story</h2><pre id=\"story\">")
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

/// Writes a merged outcome as a pull-request link when its repository is known; other outcomes stay plain.
fn outcome_html(html: &mut Html, round: &Round, link: Option<&PullLink>) {
    if matches!(
        round.life(),
        RoundLife::Closed {
            how: RoundEnd::Merged,
            ..
        }
    ) && let Some(url) = pull_request_url(pull_request(round), link)
    {
        html.raw("<a href=\"").attr(&url).raw("\">merged</a>");
        return;
    }
    html.text(outcome_text(round));
}

/// The GitHub URL shared by a round's PR label and merged outcome, when both PR and repository are known.
fn pull_request_url(pr: Option<&PullRequest>, link: Option<&PullLink>) -> Option<String> {
    let pr = pr?;
    let repo = link?.repo.as_ref()?;
    Some(format!("https://github.com/{repo}/pull/{}", pr.number))
}

/// The pull-request links of the rounds of `state`, or of the round `only` alone: the repository of each team from its
/// local origin and the draft mark from the history. A round without a pull request gets no entry. Unavailable origins
/// and histories leave the links plain, as the current teams page does.
pub(crate) async fn pull_links(home: &Home, state: &State, only: Option<&RoundId>) -> PullLinks {
    let mut links = PullLinks::default();
    for team in state.teams() {
        // The origin is read once per team, and only when one of its rounds needs a link.
        let mut repo: Option<Option<RepoSlug>> = None;
        for round in team.rounds() {
            if pull_request(round).is_none() || only.is_some_and(|id| round.id() != id) {
                continue;
            }
            let known = if let Some(known) = &repo {
                known.clone()
            } else {
                let found = origin(home, team).await;
                repo = Some(found.clone());
                found
            };
            let draft = recorded_draft(home, round).await;
            links.insert(round.id(), PullLink { repo: known, draft });
        }
    }
    links
}

/// Writes the pull request of a round: `PR #n`, a link to GitHub when `link` names its repository, with `(draft)`
/// while it is a draft, all in one `<span>` so that a phone card keeps the link and its mark in one value;
/// `local only` when there is no pull request.
fn pull_request_html(html: &mut Html, pr: Option<&PullRequest>, link: Option<&PullLink>) {
    let Some(pr) = pr else {
        html.raw("local only");
        return;
    };
    let label = format!("PR #{}", pr.number);
    html.raw("<span>");
    match pull_request_url(Some(pr), link) {
        Some(url) => {
            html.raw("<a href=\"").attr(&url).raw("\">").text(&label).raw("</a>");
        }
        None => {
            html.text(&label);
        }
    }
    if matches!(link.map(|link| link.draft), Some(DraftPull::Open)) {
        html.raw(" (draft)");
    }
    html.raw("</span>");
}

/// The pull request that delivers `round`: the one of the whole round, else the one of its split part.
fn pull_request(round: &Round) -> Option<&PullRequest> {
    round.delivered_by().or(round.part_pull_request())
}

pub(crate) mod story;

#[cfg(test)]
mod tests;
