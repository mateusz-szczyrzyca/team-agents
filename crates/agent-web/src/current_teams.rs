//! The current teams, projected from read-only harness records.

use agent_core::round_work::DraftPull;
use std::cmp::Reverse;

use agent_core::state::{Completion, ItemPhase, Member, PullRequest, Round, RunEnd, RunState, Team};
use agent_core::status::{RunOutcome, TaskStatus};

use crate::html::Html;
use agent_runtime::github::RepoSlug;

/// A team's state and optional facts from its local files.
#[derive(Debug)]
struct TeamRow<'a> {
    /// The authoritative team record.
    team: &'a Team,
    /// First unfinished step of the current holder, when known.
    step: Option<String>,
    /// GitHub destination parsed from local Git configuration.
    repo: Option<RepoSlug>,
    /// Draft status reconstructed from recorded round events.
    draft: DraftPull,
}

fn render(rows: &[TeamRow<'_>]) -> String {
    let mut visible: Vec<_> = rows.iter().filter(|row| !is_closed(row.team)).collect();
    visible.sort_by_key(|row| (activity(row.team).0, Reverse(row.team.created_at())));
    let mut html = Html::new();
    html.raw("<section id=\"current-teams\" hx-get=\"/fragment/current-teams\" hx-trigger=\"sse:state\" hx-swap=\"outerHTML\"><h2>Current teams</h2><ul>");
    for row in visible {
        render_row(&mut html, row);
    }
    html.raw("</ul></section>");
    html.finish()
}

/// The first crew member is the coordinator, or the solo task.
fn lead(team: &Team) -> Option<&Member> {
    team.crew().roster().into_iter().next().map(|(_, member)| member)
}

/// Waiting members remain visible, including when every listed item is done.
fn is_closed(team: &Team) -> bool {
    team.items()
        .iter()
        .all(|item| matches!(item.phase(), ItemPhase::Done { .. }))
        && team.crew().roster().iter().all(|(_, member)| {
            matches!(
                member.status(),
                TaskStatus::Done | TaskStatus::Stopped | TaskStatus::Failed
            )
        })
        && (!team.items().is_empty()
            || lead(team).and_then(|member| member.runs().last()).is_some_and(|run| {
                matches!(
                    run.state(),
                    RunState::Ended {
                        end: RunEnd::Reported {
                            outcome: RunOutcome::Done
                        },
                        ..
                    }
                )
            }))
}

/// The most active crew status and its sorting rank; an empty roster has the waiting label.
fn activity(team: &Team) -> (u8, &'static str) {
    team.crew()
        .roster()
        .iter()
        .map(|(_, member)| match member.status() {
            TaskStatus::Running => (0, "running"),
            TaskStatus::Questions => (1, "asking"),
            TaskStatus::Waiting => (2, "waiting"),
            TaskStatus::Paused => (3, "paused"),
            TaskStatus::Queued => (4, "waiting"),
            TaskStatus::Stopped => (4, "stopped"),
            TaskStatus::Failed => (4, "failed"),
            TaskStatus::Done => (4, "done"),
        })
        .min_by_key(|(rank, _)| *rank)
        .map_or((4, "waiting"), |status| status)
}

/// The most recently opened round, with its ID breaking equal timestamps deterministically.
fn newest_round(team: &Team) -> Option<&Round> {
    team.open_rounds().max_by_key(|round| (round.opened_at(), round.id()))
}

/// The pull shown for a split part, delivery claim or ordinary item.
fn pull<'a>(team: &'a Team, round: &'a Round) -> Option<&'a PullRequest> {
    if let Some(pr) = round.part_pull_request().or_else(|| round.delivered_by()) {
        return Some(pr);
    }
    match team.item(round.item()?)?.phase() {
        ItemPhase::Pending | ItemPhase::InProgress { .. } => None,
        ItemPhase::InReview { pr, .. } | ItemPhase::Fixing { pr, .. } | ItemPhase::Approved { pr, .. } => Some(pr),
        ItemPhase::Done {
            completion: Completion::Merged { pr, .. },
        } => Some(pr),
        ItemPhase::Done {
            completion: Completion::Listed,
        } => None,
    }
}

fn link(html: &mut Html, url: &str, text: &str) {
    html.raw("<a href=\"").attr(url).raw("\">").text(text).raw("</a>");
}

fn render_row(html: &mut Html, row: &TeamRow<'_>) {
    let team = row.team;
    html.raw("<li data-team=\"").attr(team.id().as_str()).raw("\">");
    link(html, &format!("/team/{}", team.id()), team.id().as_str());
    html.text(" ").text(activity(team).1).text(" at ");
    if let Some(lead) = lead(team) {
        link(
            html,
            &format!("/task/{}", lead.task()),
            &team.task_list().list().display_short_desc(),
        );
    }
    if let Some(round) = newest_round(team) {
        if let Some(item) = round.item() {
            html.text(&format!(", item {item}"));
        }
        if let Some(step) = &row.step {
            html.text(" ").text(step);
        }
        html.text(", ");
        if let Some(pr) = pull(team, round) {
            let label = format!("PR #{}", pr.number);
            match &row.repo {
                Some(repo) => link(html, &format!("https://github.com/{repo}/pull/{}", pr.number), &label),
                None => {
                    html.text(&label);
                }
            }
            if row.draft == DraftPull::Open {
                html.text(" (draft)");
            }
        } else {
            html.text("local only");
        }
    }
    html.raw("</li>");
}

#[cfg(test)]
mod tests;
