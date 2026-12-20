//! What a team's run is told beyond the working context: the team it is in, why it starts now, and what it is asked.

use agent_core::config::PublicationMode;
use agent_core::ids::{BranchName, ItemId};
use agent_core::kinds::Role;
use agent_core::prompt::{PromptError, TeamPrompt, Variables, VariablesError};
use agent_core::state::Team;
use agent_runtime::agentbus::DelegationRequest;
use agent_runtime::run::compose::{ComposeError, PlanStart, PromptTexts, new_plan_section, numbered_item_sections};
use agent_runtime::team_prompts::{RenderTeamTextError, TeamPrompts};

/// Why a team's task starts a run now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::daemon) enum Why {
    /// The bus woke it: a message or a board item waits for it.
    Woken,
    /// It is given the item with this number.
    Assigned(ItemId),
    /// A worker is asked to serve this request.
    Delegated(Box<DelegationRequest>),
    /// A reviewer is asked for the review of a pull request; the request is what its prompt says.
    Review,
    /// An independent investigator checks the security of an approved pull request.
    Security,
    /// A security checker's report cannot be read: it is asked for again, and `String` is the problem its prompt names.
    SecurityReport(String),
    /// The reviewers asked for changes: the lead is given the fix pass; the findings are what its prompt says.
    FixPass,
    /// GitHub refused to merge an approved pull request for a conflict: the lead is given the merge of the base or the
    /// question, which the autopilot writes from the state of its items.
    MergeConflict,
    /// The fix passes are used up: the lead is to ask the human; the question is what its prompt says.
    AskHuman,
    /// A reviewer's report had no verdict: it is asked for again.
    VerdictMissing,
    /// A review report needs a correction at a specific line.
    ReviewFormat(crate::daemon::review::ReportRefusal),
    /// The checks before a review hold the round back: the lead is sent back with the reasons, or put the question of the
    /// checks to the human; what its prompt says is made from the record of the checks.
    Checks,
    /// The lead is done and the gate has not passed at the tip of its branch: it is sent back with this text.
    Gate(String),
    /// Every task of the team sleeps and an item is unfinished: the lead is woken with this text.
    Asleep(String),
    /// A run ended without a STATUS: line and is asked again.
    NoStatus,
    /// The harness cut a run that ignored the reminder to commit: its session is resumed with the order to commit.
    CommitOrder {
        /// The changed lines that stayed uncommitted.
        lines: u64,
        /// The whole minutes they stayed so after the reminder.
        minutes: u64,
    },
}

/// What a run is shaped from.
#[derive(Debug, Clone, Copy)]
pub(in crate::daemon) struct TeamRun<'a> {
    /// The team.
    pub(in crate::daemon) team: &'a Team,
    /// The place of the member in the team.
    pub(in crate::daemon) role: Role,
    /// The branch the member works on now.
    pub(in crate::daemon) branch: &'a BranchName,
    /// The branch the team's branches start from.
    pub(in crate::daemon) base: &'a BranchName,
    /// Why the run starts, if it is not the plain continuation of the task.
    pub(in crate::daemon) why: Option<&'a Why>,
    /// Whether the run starts a session; a resumed session already holds the context.
    pub(in crate::daemon) new_session: bool,
}

/// Why a prompt cannot be shaped.
#[derive(Debug, thiserror::Error)]
pub(in crate::daemon) enum TeamPromptError {
    /// A text of the team cannot be rendered.
    #[error("cannot render a text of the team")]
    Render(#[from] RenderTeamTextError),
    /// An item of the task list cannot be rendered.
    #[error("cannot render an item")]
    Item(#[from] ComposeError),
    /// A variable name of the program is not valid.
    #[error("a variable of a text is not valid")]
    Variable(#[from] VariablesError),
    /// A text of the team does not fit the values.
    #[error("a text of the team does not take the values it is given")]
    Values(#[from] PromptError),
    /// The item a member is given is not in the task list: a mistake of the daemon.
    #[error("item {item} is not in the task list")]
    NoSuchItem {
        /// The item.
        item: ItemId,
    },
}

/// Between two sections: a blank line, as in the prompt of a task; also between the reason of a failed request and what
/// the worker said.
pub(super) const SECTION_SEPARATOR: &str = "\n\n";

/// What the names of nobody are written as.
const NOBODY: &str = "none";

/// The prompt of `run`, made from `composed`, the prompt of the task as it is without a team.
///
/// A session that starts is told the team after its prompt; a session that goes on already knows it. What starts the run
/// follows: a wake-up, an item, a request. A resumed session gets only that, because the rest is in it.
///
/// # Errors
/// [`TeamPromptError`].
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the run starts go through shape_for_plan; the prompt tests use the plan-less form"
    )
)]
pub(in crate::daemon) fn shape(
    texts: &TeamPrompts,
    harness: &PromptTexts<'_>,
    run: &TeamRun<'_>,
    composed: String,
) -> Result<String, TeamPromptError> {
    shape_for_plan(texts, harness, run, composed, PlanStart::Continued)
}

/// The prompt of `run` as [`shape`] makes it, whose `plan` is [`PlanStart::Closed`] when the run starts another item.
///
/// # Errors
/// [`TeamPromptError`].
pub(in crate::daemon) fn shape_for_plan(
    texts: &TeamPrompts,
    harness: &PromptTexts<'_>,
    run: &TeamRun<'_>,
    composed: String,
    plan: PlanStart,
) -> Result<String, TeamPromptError> {
    if !matches!(run.role, Role::Coordinator | Role::Member | Role::Worker) {
        return Ok(composed);
    }
    let reason = match run.why {
        // What the autopilot tells a run is added to its prompt from the state, not from the reason (`owner/rounds.rs`).
        None
        | Some(
            Why::Review
            | Why::Security
            | Why::SecurityReport(_)
            | Why::FixPass
            | Why::MergeConflict
            | Why::AskHuman
            | Why::VerdictMissing
            | Why::ReviewFormat(_)
            | Why::Checks
            | Why::Gate(_)
            | Why::Asleep(_)
            | Why::NoStatus
            | Why::CommitOrder { .. },
        ) => Vec::new(),
        Some(Why::Woken) => vec![wake(texts, run)?],
        // The prompt of a session that starts names the item its member has; only a resumed one is told of a new item.
        Some(Why::Assigned(_)) if run.new_session => Vec::new(),
        Some(Why::Assigned(item)) => assignment(texts, harness, run, *item, plan)?,
        Some(Why::Delegated(request)) => vec![delegation(texts, request)?],
    };
    let mut sections = Vec::new();
    if run.new_session {
        sections.push(composed);
        sections.push(context(texts, run)?);
    } else if reason.is_empty() {
        return Ok(composed);
    }
    sections.extend(reason);
    let mut prompt = sections
        .iter()
        .map(|section| section.trim_end())
        .collect::<Vec<_>>()
        .join(SECTION_SEPARATOR);
    prompt.push('\n');
    Ok(prompt)
}

/// The prompt of `run` as [`shape`] makes it, told what the human `answers` to the questions the last run asked.
///
/// A session that starts gets the answers at the end of everything it is told. A resumed session gets them instead of
/// the whole task, followed by what the team wakes it for, which is shaped from an empty prompt: the reason of the run,
/// or nothing.
///
/// # Errors
/// [`TeamPromptError`].
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the run starts go through shape_with_answers_for_plan; the prompt tests use the plan-less form"
    )
)]
pub(in crate::daemon) fn shape_with_answers(
    texts: &TeamPrompts,
    harness: &PromptTexts<'_>,
    run: &TeamRun<'_>,
    composed: String,
    answers: Option<&str>,
) -> Result<String, TeamPromptError> {
    shape_with_answers_for_plan(texts, harness, run, composed, answers, PlanStart::Continued)
}

/// The prompt of `run` as [`shape_with_answers`] makes it, whose `plan` is [`PlanStart::Closed`] when the run starts
/// another item.
///
/// # Errors
/// [`TeamPromptError`].
pub(in crate::daemon) fn shape_with_answers_for_plan(
    texts: &TeamPrompts,
    harness: &PromptTexts<'_>,
    run: &TeamRun<'_>,
    composed: String,
    answers: Option<&str>,
    plan: PlanStart,
) -> Result<String, TeamPromptError> {
    let Some(answers) = answers else {
        let shaped = shape_for_plan(texts, harness, run, composed, plan)?;
        return with_assignment(texts, run, shaped);
    };
    if run.new_session {
        let shaped = shape_for_plan(texts, harness, run, composed, plan)?;
        return with_assignment(texts, run, join_sections(&shaped, answers));
    }
    let reason = shape_for_plan(texts, harness, run, String::new(), plan)?;
    with_assignment(texts, run, join_sections(answers, &reason))
}

/// Adds assignment context after the resumed or new-session prompt.
fn with_assignment(texts: &TeamPrompts, run: &TeamRun<'_>, prompt: String) -> Result<String, TeamPromptError> {
    with_tier(texts, run, with_part(texts, run, prompt)?)
}

/// Adds the approved part scope even when the session resumes with only an answer or assignment.
fn with_part(texts: &TeamPrompts, run: &TeamRun<'_>, mut prompt: String) -> Result<String, TeamPromptError> {
    for round in run.team.open_rounds() {
        let (Some(parent), Some(key)) = (round.item(), round.part()) else {
            continue;
        };
        let assigned = run.team.item(parent).is_some_and(|item| match item.phase() {
            agent_core::state::ItemPhase::InProgress { branch, .. }
            | agent_core::state::ItemPhase::Fixing { branch, .. } => branch == run.branch,
            agent_core::state::ItemPhase::Pending
            | agent_core::state::ItemPhase::InReview { .. }
            | agent_core::state::ItemPhase::Approved { .. }
            | agent_core::state::ItemPhase::Done { .. } => false,
        });
        if !assigned {
            continue;
        }
        let Some(plan) = run.team.splits().iter().find(|plan| plan.parent() == parent) else {
            continue;
        };
        let Some((id, part)) = plan.entries().find(|(id, _)| id.key() == key) else {
            continue;
        };
        let previous = run
            .team
            .rounds()
            .iter()
            .filter(|earlier| earlier.item() == Some(parent))
            .filter_map(|earlier| {
                Some(format!(
                    "- {}{}: pull request #{} (/pull/{}; branch `{}`)",
                    parent,
                    earlier.part()?,
                    earlier.part_pull_request()?.number,
                    earlier.part_pull_request()?.number,
                    earlier.part_pull_request()?.branch
                ))
            })
            .collect::<Vec<_>>()
            .join("\n");
        let values = Variables::new()
            .with("part", id.to_string())?
            .with("title", &part.title)?
            .with("delivers", &part.delivers)?
            .with("checks", &part.checks)?
            .with("previous", if previous.is_empty() { "none" } else { &previous })?;
        prompt = join_sections(&prompt, &texts.render(TeamPrompt::Part, &values)?);
    }
    Ok(prompt)
}

/// Explains the capability choice only to the run holding the assignment branch.
fn with_tier(texts: &TeamPrompts, run: &TeamRun<'_>, prompt: String) -> Result<String, TeamPromptError> {
    for (role, member) in run.team.crew().roster() {
        let assigned = run.team.items().iter().find(|item| match item.phase() {
            agent_core::state::ItemPhase::InProgress { assignee, branch }
            | agent_core::state::ItemPhase::Fixing { assignee, branch, .. } => {
                branch == run.branch && assignee.as_str() == member.agent().name()
            }
            agent_core::state::ItemPhase::Pending
            | agent_core::state::ItemPhase::InReview { .. }
            | agent_core::state::ItemPhase::Approved { .. }
            | agent_core::state::ItemPhase::Done { .. } => false,
        });
        let Some(item) = assigned else {
            continue;
        };
        let required = agent_core::decide::assign::dispatch::required_tier(run.team, item.id());
        let values = Variables::new()
            .with("required", required.as_str())?
            .with("agent", member.agent().name())?
            .with("tier", member.agent().tier().as_str())?;
        let text = match role {
            Role::Coordinator => TeamPrompt::TierCoordinator,
            Role::Solo | Role::Member | Role::Worker | Role::Reviewer | Role::Investigator | Role::Security => {
                TeamPrompt::TierMember
            }
        };
        return Ok(join_sections(&prompt, &texts.render(text, &values)?));
    }
    Ok(prompt)
}

/// `first` and `second` as two sections of a prompt; an empty one leaves the other as it is.
fn join_sections(first: &str, second: &str) -> String {
    if second.trim().is_empty() {
        return first.to_owned();
    }
    if first.trim().is_empty() {
        return second.to_owned();
    }
    format!("{}{SECTION_SEPARATOR}{second}", first.trim_end())
}

/// The team text of a team that publishes its items with `publication`: `per_item` when each item has its own branch
/// and pull request, `integration` when the items are published together.
const fn by_publication(publication: PublicationMode, integration: TeamPrompt, per_item: TeamPrompt) -> TeamPrompt {
    match publication {
        PublicationMode::Integration => integration,
        PublicationMode::PerItem => per_item,
    }
}

/// The team the member is in: who, and on which branch it works.
fn context(texts: &TeamPrompts, run: &TeamRun<'_>) -> Result<String, TeamPromptError> {
    let crew = run.team.crew();
    let names = |role: Role| -> String {
        let named: Vec<&str> = crew
            .roster()
            .into_iter()
            .filter(|(of, _)| *of == role)
            // The names the team's bus knows, which its members write to.
            .map(|(_, member)| member.agent().name())
            .collect();
        if named.is_empty() {
            NOBODY.to_owned()
        } else {
            named.join(", ")
        }
    };
    let values = Variables::new()
        .with("team", run.team.id().as_str())?
        .with("coordinator", names(Role::Coordinator))?
        .with("members", names(Role::Member))?
        .with("workers", names(Role::Worker))?
        .with("branch", run.branch.as_str())?
        .with("base", run.base.as_str())?;
    Ok(texts.render(
        by_publication(run.team.publication(), TeamPrompt::Context, TeamPrompt::ContextPerItem),
        &values,
    )?)
}

/// What a run is told when it is resumed after the harness cut it for ignoring the reminder to commit: `lines` changed
/// lines stayed uncommitted for `minutes` minutes.
///
/// # Errors
/// [`TeamPromptError`] when the text of the order does not take the values.
pub(in crate::daemon) fn commit_order(
    texts: &TeamPrompts,
    lines: u64,
    minutes: u64,
) -> Result<String, TeamPromptError> {
    let values = Variables::new()
        .with("lines", lines.to_string())?
        .with("minutes", minutes.to_string())?;
    Ok(texts.render(TeamPrompt::CommitOrder, &values)?)
}

/// What a member whose sleep a message ended is told.
fn wake(texts: &TeamPrompts, run: &TeamRun<'_>) -> Result<String, TeamPromptError> {
    let values = Variables::new().with("team", run.team.id().as_str())?;
    Ok(texts.render(TeamPrompt::Wake, &values)?)
}

/// What a resumed member is told when it is given `item`: the new branch, then the item.
fn assignment(
    texts: &TeamPrompts,
    harness: &PromptTexts<'_>,
    run: &TeamRun<'_>,
    item: ItemId,
    plan: PlanStart,
) -> Result<Vec<String>, TeamPromptError> {
    let listed = run
        .team
        .task_list()
        .list()
        .item(item)
        .ok_or(TeamPromptError::NoSuchItem { item })?;
    let values = Variables::new()
        .with("item_id", item.to_string())?
        .with("branch", run.branch.as_str())?
        .with("base", run.base.as_str())?;
    let mut sections = vec![texts.render(
        by_publication(
            run.team.publication(),
            TeamPrompt::Assignment,
            TeamPrompt::AssignmentPerItem,
        ),
        &values,
    )?];
    sections.extend(numbered_item_sections(harness, listed)?);
    sections.extend(new_plan_section(harness, listed, plan)?);
    Ok(sections)
}

/// Shapes the prompt of a pool worker for `request`: the composed prompt and the delegation section alone,
/// without any team context, coordinator details, or member chatter.
pub(in crate::daemon) fn shape_pool_worker(
    texts: &TeamPrompts,
    composed: &str,
    request: &DelegationRequest,
) -> Result<String, TeamPromptError> {
    let mut sections = vec![composed.trim_end().to_owned()];
    sections.push(delegation(texts, request)?.trim_end().to_owned());
    let mut prompt = sections.join(SECTION_SEPARATOR);
    prompt.push('\n');
    Ok(prompt)
}

/// What a worker is told when it is asked to serve `request`.
fn delegation(texts: &TeamPrompts, request: &DelegationRequest) -> Result<String, TeamPromptError> {
    let values = Variables::new()
        .with("requester", request.from.as_str())?
        .with("request_id", request.id.number().to_string())?
        .with("requester_worktree", request.worktree.display().to_string())?
        .with("requester_branch", request.branch.as_str())?
        .with("request", &request.request)?
        .with("context", &request.context)?;
    Ok(texts.render(TeamPrompt::Delegation, &values)?)
}

#[cfg(test)]
mod tests;
