//! The current teams, projected from read-only harness records.

use agent_core::round_work::DraftPull;
use std::cmp::Reverse;

use agent_core::state::{Completion, ItemPhase, Member, PullRequest, Round, Team};
use agent_core::status::TaskStatus;

use crate::closed::is_closed;
use crate::html::{Html, Markup};
use crate::state_word::state_word;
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

fn render(rows: &[TeamRow<'_>]) -> Markup {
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

/// The most active crew status and its sorting rank; an empty roster has the waiting label.
fn activity(team: &Team) -> (u8, &'static str) {
    let has_round = team.open_rounds().next().is_some();
    team.crew()
        .roster()
        .iter()
        .map(|(_, member)| match (member.status(), has_round) {
            (TaskStatus::Running, true) => (0, "running"),
            (TaskStatus::Questions, _) => (1, "asking"),
            (TaskStatus::Waiting, _) | (TaskStatus::Running, false) => (2, "waiting"),
            (TaskStatus::Paused, _) => (3, "paused"),
            (TaskStatus::Queued, _) | (TaskStatus::Stopped | TaskStatus::Failed | TaskStatus::Done, false) => {
                (4, "waiting")
            }
            (TaskStatus::Stopped, true) => (4, "stopped"),
            (TaskStatus::Failed, true) => (4, "failed"),
            (TaskStatus::Done, true) => (4, "done"),
        })
        .min_by_key(|(rank, _)| *rank)
        .unwrap_or((4, "waiting"))
}

/// The most recently opened round, with its ID breaking equal timestamps deterministically.
pub(crate) fn newest_round(team: &Team) -> Option<&Round> {
    team.open_rounds().max_by_key(|round| (round.opened_at(), round.id()))
}

/// The pull shown for a split part, delivery claim or ordinary item.
pub(crate) fn pull<'a>(team: &'a Team, round: &'a Round) -> Option<&'a PullRequest> {
    if let Some(pr) = round.part_pull_request().or_else(|| round.delivered_by()) {
        return Some(pr);
    }
    match team.item(round.item()?)?.phase() {
        ItemPhase::InReview { pr, .. }
        | ItemPhase::Fixing { pr, .. }
        | ItemPhase::Approved { pr, .. }
        | ItemPhase::Done {
            completion: Completion::Merged { pr, .. },
        } => Some(pr),
        ItemPhase::Pending
        | ItemPhase::InProgress { .. }
        | ItemPhase::Done {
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
    html.text(" ");
    state_word(html, activity(team).1);
    html.text(" at ");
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

/// Builds the block from state and optional read-only local facts.
/// Missing, unreadable or invalid plans omit the step; unavailable origins or history omit links or draft labels.
pub(crate) async fn block(home: &agent_runtime::store::Home, state: &agent_core::state::State) -> Markup {
    let mut rows = Vec::new();
    for team in state.teams().iter().filter(|team| !is_closed(team)) {
        let mut row = TeamRow {
            team,
            step: None,
            repo: None,
            draft: DraftPull::Absent,
        };
        if let Some(round) = newest_round(team) {
            row.step = plan_step(home, team, round).await;
            if pull(team, round).is_some() {
                row.repo = origin(home, team).await;
                row.draft = recorded_draft(home, round).await;
            }
        }
        rows.push(row);
    }
    render(&rows)
}

/// The solo task, or the uniquely assigned current holder; never a historical round participant.
fn holder<'a>(team: &'a Team, round: &Round) -> Option<&'a Member> {
    let roster = team.crew().roster();
    if let Some((agent_core::kinds::Role::Solo, member)) = roster.first() {
        return Some(member);
    }
    let assignee = team
        .part_assignments()
        .get(round.id())
        .or_else(|| match team.item(round.item()?)?.phase() {
            ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => Some(assignee),
            ItemPhase::Pending | ItemPhase::InReview { .. } | ItemPhase::Approved { .. } | ItemPhase::Done { .. } => {
                None
            }
        })?;
    let mut candidates = roster
        .into_iter()
        .map(|(_, member)| member)
        .filter(|member| member.agent().agent_name() == *assignee);
    match (candidates.next(), candidates.next()) {
        (Some(member), None) => Some(member),
        (None, _) | (Some(_), Some(_)) => None,
    }
}

/// Plans are optional snapshots outside the daemon cache, bounded like the existing task-list parser.
async fn plan_step(home: &agent_runtime::store::Home, team: &Team, round: &Round) -> Option<String> {
    task_plan_step(home, team, holder(team, round)?.task()).await
}

/// The first unfinished step in a task's optional plan snapshot; missing or invalid plans omit the step.
pub(crate) async fn task_plan_step(
    home: &agent_runtime::store::Home,
    team: &Team,
    task: &agent_core::ids::TaskId,
) -> Option<String> {
    use agent_core::plan::StepState;
    let plan = task_plan(home, team, task).await?;
    plan.steps()
        .find(|step| matches!(step.state(), StepState::Todo | StepState::InHand))
        .map(|step| format!("{} {}", step.id(), step.title()))
}

/// The plan of `task` in its worktree, every step in its order; `None` when the plan is missing, unreadable or does not
/// parse, and then the plan is omitted from the page.
pub(crate) async fn task_plan(
    home: &agent_runtime::store::Home,
    team: &Team,
    task: &agent_core::ids::TaskId,
) -> Option<agent_core::plan::Plan> {
    use agent_core::plan::{PLAN_FILE, parse_plan};
    let path = home.worktree_dir(team.repo(), task).join(PLAN_FILE);
    let text = match agent_runtime::text_file::read_text_file(&path, agent_core::task_list::MAX_TASK_LIST_BYTES).await {
        Ok(Some(file)) => file.text,
        // Missing and unreadable plans both have the specified omitted-step presentation.
        Ok(None) | Err(_) => return None,
    };
    // A plan that does not parse is omitted, as a missing one is.
    parse_plan(&text).ok()
}

/// Local-only Git configuration lookup; any unavailable or unusable origin keeps the plain PR label.
pub(crate) async fn origin(home: &agent_runtime::store::Home, team: &Team) -> Option<RepoSlug> {
    use agent_runtime::git::{CommitIdentity, Git, GitLimits};
    let lead = lead(team)?;
    let path = home.worktree_dir(team.repo(), lead.task());
    let Ok(dir) = path.to_str()?.parse::<agent_core::config::AbsolutePath>() else {
        return None;
    };
    let identity = CommitIdentity::for_agent(&agent_core::config::GitIdentity::default(), &lead.agent().agent_name());
    let limits = GitLimits {
        local_timeout: std::time::Duration::from_secs(2),
        ..GitLimits::default()
    };
    let Ok(url) = Git::new(dir, identity).with_limits(limits).origin_url().await else {
        return None;
    };
    let Ok(repo) = RepoSlug::from_remote_url(&url) else {
        return None;
    };
    Some(repo)
}

/// SQLite stays off the async runtime. Unavailable history, including a failed worker, means no draft label.
pub(crate) async fn recorded_draft(home: &agent_runtime::store::Home, round: &Round) -> DraftPull {
    use agent_core::history::Record;
    let path = home.history_file();
    let id = round.id().clone();
    let result = tokio::task::spawn_blocking(move || {
        let reader = agent_runtime::history::Reader::open(&path)?;
        let records = reader.round_records(&id)?;
        Ok::<_, agent_runtime::history::ReadError>(agent_core::round_work::draft_pull(records.iter().filter_map(
            |record| match &record.record {
                Record::Event(event) => Some(&event.event),
                Record::Team(_)
                | Record::Round(_)
                | Record::Run(_)
                | Record::Launch(_)
                | Record::Step(_)
                | Record::RunStopCause { .. }
                | Record::RunEnd(_)
                | Record::Changes(_)
                | Record::Snapshot(_)
                | Record::Session(_) => None,
            },
        )))
    })
    .await;
    match result {
        Ok(Ok(draft)) => draft,
        // The dashboard still renders authoritative state when optional history is unavailable.
        Ok(Err(_)) | Err(_) => DraftPull::Absent,
    }
}

#[cfg(test)]
mod tests;
