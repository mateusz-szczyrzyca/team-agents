//! The pages of the rounds: the list `/rounds` and one round `/round/<id>`. Read-only; every value goes through the
//! escaping builder of this crate.

use std::cmp::Reverse;

use agent_core::local_time::Zone;
use agent_core::state::{ItemPhase, PullRequest, Round, RoundLife, State, Team, Timestamp};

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

/// The HTML of page `page` (1-based) of the rounds list, `per_page` rounds to a page; `now` is the moment the page is
/// built, `None` when the clock could not be read. A page beyond the last one is empty.
pub(crate) fn rounds_page_at(
    state: &State,
    zone: Zone,
    now: Option<Timestamp>,
    page: usize,
    per_page: usize,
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
        html.raw("<table id=\"rounds\"><thead><tr><th>Round</th><th>Item</th><th>Team</th><th>Holder</th><th>Start</th><th>Duration</th><th>PR</th><th>Outcome</th></tr></thead><tbody>");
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
        .raw("</a></td><td>");
    match round.item() {
        Some(item) => {
            html.text(&item.to_string());
        }
        None => {
            html.raw("whole list");
        }
    }
    html.raw("</td><td><a href=\"/team/")
        .attr(entry.team.id().as_str())
        .raw("\">")
        .text(entry.team.id().as_str())
        .raw("</a></td><td>");
    html.text(holder(entry.team, round).unwrap_or("-"));
    html.raw("</td><td>")
        .text(&zone.stamp(round.opened_at()))
        .raw("</td><td>");
    match duration(round, now) {
        Some(text) => {
            html.text(&text);
        }
        None => {
            html.raw("-");
        }
    }
    html.raw("</td><td>");
    match pull_request(round) {
        Some(pr) => {
            html.text(&format!("PR #{}", pr.number));
        }
        None => {
            html.raw("local only");
        }
    }
    html.raw("</td><td>");
    match round.life() {
        RoundLife::Open => {
            html.raw("open");
        }
        RoundLife::Closed { how, .. } => {
            html.text(how.as_str());
        }
    }
    html.raw("</td></tr>");
}

/// The member who works on the item of `round` now; `None` when the round has no item or the item waits.
fn holder<'a>(team: &'a Team, round: &Round) -> Option<&'a str> {
    let item = round.item()?;
    match team.item(item)?.phase() {
        ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => Some(assignee.as_str()),
        ItemPhase::Pending | ItemPhase::InReview { .. } | ItemPhase::Approved { .. } | ItemPhase::Done { .. } => None,
    }
}

/// How long the round has lasted: to its end when it is closed, to `now` when it is open; `None` when it is open and
/// the clock is unknown.
fn duration(round: &Round, now: Option<Timestamp>) -> Option<String> {
    let end = match round.life() {
        RoundLife::Open => now?,
        RoundLife::Closed { at, .. } => *at,
    };
    let seconds = (end.as_utc() - round.opened_at().as_utc()).whole_seconds().max(0);
    Some(format!(
        "{}:{:02}:{:02}",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    ))
}

/// The pull request that delivers `round`: the one of the whole round, else the one of its split part.
fn pull_request(round: &Round) -> Option<&PullRequest> {
    round.delivered_by().or(round.part_pull_request())
}

mod story;

#[cfg(test)]
mod tests;
