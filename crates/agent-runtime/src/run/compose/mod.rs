//! The prompt of a run: its sections, each rendered from its template, joined.
//!
//! A first run gets the working context, its role, the rules of its tier, the brief of the task list, its item — a
//! coordinator, the items of its team in full, each with who has it — and its last checkpoint; a run that resumes a session gets what the interruption was, because the session already holds
//! the rest. No wording lives here: every section is a template of the catalogs (`prompts/harness/run/`,
//! `prompts/agent/` and its siblings), and this module only chooses and fills them.

use std::num::NonZeroU32;
use std::path::Path;

use agent_core::config::{Minutes, PublicationMode, RepoName};
use agent_core::ids::TaskId;
use agent_core::kinds::{Role, Tier};
use agent_core::prompt::{HarnessPrompt, PromptId, Variables, VariablesError};
use agent_core::task_list::Item;

use crate::harness_prompts::{HarnessPrompts, RenderTextError};
use crate::prompts::{PromptLoader, RenderPromptError};

mod briefing;
mod checkpoint;
mod sandboxed;
mod serena;

pub use briefing::{
    Briefing, BriefingAnswer, BriefingCommit, BriefingFindings, BriefingMessage, BriefingNotes, BriefingPullRequest,
    BriefingReview, BriefingRun, BriefingStep, PlanHeadings, ReviewStanding, briefing_variables,
    briefing_variables_with,
};
pub use checkpoint::{CheckpointFacts, NO_CONTENT, checkpoint_state_variables};
pub use sandboxed::SandboxedRun;
pub use serena::{Serena, serena_section};

/// Why a run is resumed instead of started: what its prompt tells the agent about the interruption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeReason {
    /// The watchdog killed the last run after this long without activity.
    Hang {
        /// The watchdog's limit.
        after: Minutes,
    },
    /// The harness was restarted while the run was going.
    Restart,
    /// The run stopped on a provider's limit, which is over now.
    Limit,
    /// The previous run exhausted its own turn budget.
    TurnLimit,
    /// The previous run ended without a STATUS: line.
    NoStatus,
    /// The previous run ended with a report in this session.
    Reported,
    /// The harness cut the previous run because `lines` changed lines stayed uncommitted for `minutes` minutes after the
    /// reminder to commit. Its text is of the team catalog, which this module has no part of: the daemon puts it in
    /// place of the prompt this module composes for it, which is empty.
    CommitOrder {
        /// The changed lines that stayed uncommitted.
        lines: u64,
        /// The whole minutes they stayed so after the reminder.
        minutes: u64,
    },
}

/// Whether the prompt starts a session or continues one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// A new session: the whole context.
    First,
    /// A session that goes on: only what happened.
    Resume(ResumeReason),
}

/// What a prompt is made of.
#[derive(Debug, Clone, Copy)]
pub struct PromptInput<'a> {
    /// Starting or resuming.
    pub kind: PromptKind,
    /// The agent's name.
    pub agent: &'a str,
    /// The agent's tier: it decides which developer rules it gets.
    pub tier: Tier,
    /// The agent's place in its team.
    pub role: Role,
    /// The task.
    pub task: &'a TaskId,
    /// The repository.
    pub repo: &'a RepoName,
    /// The git worktree the agent works in.
    pub worktree: &'a Path,
    /// The file the agent writes its next questions to.
    pub questions_file: &'a Path,
    /// The number of those questions.
    pub number: NonZeroU32,
    /// The brief of the task list; may be empty.
    pub brief: &'a str,
    /// The item the agent works on, if it has one.
    pub item: Option<&'a Item>,
    /// Whether the assignment differs from the previous run's last round (or it had no round).
    pub item_changed: bool,
    /// The saved first prompt of this session, when available.
    pub session_prompt: Option<&'a Path>,
    /// The items of the team, for the coordinator that leads it; empty for everybody else.
    pub team_items: &'a [TeamItem<'a>],
    /// The agent's last checkpoint, if there is one.
    pub checkpoint: Option<&'a str>,
    /// Whether the run is given Serena, whose section a first prompt then has.
    pub serena: Serena,
    /// Whether the run is sandboxed (its agent's sandbox mode is not `off`): its first prompt then says which refs the
    /// harness fetched before the run and that `git fetch` fails in the sandbox.
    pub sandboxed: SandboxedRun,
}

/// An item of the team a coordinator leads, and who has it.
#[derive(Debug, Clone, Copy)]
pub struct TeamItem<'a> {
    /// The item.
    pub item: &'a Item,
    /// The member that works on it now; `None` when nobody does.
    pub assignee: Option<&'a str>,
}

/// The two loaded catalogs a prompt is made from.
#[derive(Debug, Clone, Copy)]
pub struct PromptTexts<'a> {
    /// The run prompts of the harness.
    pub harness: &'a HarnessPrompts,
    /// The rules of the developer and of the reviewer.
    pub rules: &'a PromptLoader,
}

/// Why a prompt could not be composed.
#[derive(Debug, thiserror::Error)]
pub enum ComposeError {
    /// A text of the harness could not be rendered.
    #[error("cannot render a text of the harness")]
    Harness(#[from] RenderTextError),
    /// The rules could not be rendered.
    #[error("cannot render the rules")]
    Rules(#[from] RenderPromptError),
    /// A variable name of the program is not valid.
    #[error("a variable of a text is not valid")]
    Variable(#[from] VariablesError),
}

/// Whether the plan the run is to write belongs to an item that the task's previous run did not work on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStart {
    /// The run works for the item of the run before it: its plan goes on.
    Continued,
    /// The run starts another item (or the next part of a split): the plan of the item before is closed.
    Closed,
}

/// The prompt of `input`, for a run whose plan goes on.
///
/// # Errors
/// [`ComposeError`] when a text does not take the values this module gives it: a mistake of the installation's
/// prompt files that [`HarnessPrompts::load`] checks at start, or of the program.
pub fn compose(texts: &PromptTexts<'_>, input: &PromptInput<'_>) -> Result<String, ComposeError> {
    compose_with_publication(texts, input, PublicationMode::Integration)
}

/// The prompt of `input` for a team that publishes its items with `publication`.
///
/// # Errors
/// [`ComposeError`] as for [`compose`].
pub fn compose_with_publication(
    texts: &PromptTexts<'_>,
    input: &PromptInput<'_>,
    publication: PublicationMode,
) -> Result<String, ComposeError> {
    compose_with_plan_and_publication(texts, input, PlanStart::Continued, publication)
}

/// The prompt of `input`, told when `plan` is [`PlanStart::Closed`] that the plan starts anew.
///
/// # Errors
/// [`ComposeError`] as for [`compose`].
pub fn compose_with_plan(
    texts: &PromptTexts<'_>,
    input: &PromptInput<'_>,
    plan: PlanStart,
) -> Result<String, ComposeError> {
    compose_with_plan_and_publication(texts, input, plan, PublicationMode::Integration)
}

/// The prompt of `input` for a team that publishes its items with `publication`, told when `plan` is
/// [`PlanStart::Closed`] that the plan starts anew.
///
/// # Errors
/// [`ComposeError`] as for [`compose`].
pub fn compose_with_plan_and_publication(
    texts: &PromptTexts<'_>,
    input: &PromptInput<'_>,
    plan: PlanStart,
    publication: PublicationMode,
) -> Result<String, ComposeError> {
    let mut sections = match input.kind {
        PromptKind::First => first_sections(texts, input, plan, publication)?,
        PromptKind::Resume(reason) => vec![resume_section(texts, reason, input.session_prompt)?],
    };
    if input.kind == PromptKind::Resume(ResumeReason::Reported) {
        if let Some(item) = input.item {
            if input.item_changed {
                sections.extend(numbered_item_sections(texts, item)?);
            }
            // The next part of a split is the same item: its plan starts anew all the same.
            sections.extend(new_plan_section(texts, item, plan)?);
        }
        if input.role == Role::Coordinator {
            sections.extend(team_item_sections(texts, input.team_items, publication)?);
        }
    }
    if let Some(checkpoint) = input.checkpoint {
        let values = Variables::new().with("checkpoint", checkpoint)?;
        sections.push(texts.harness.render(HarnessPrompt::Checkpoint, &values)?);
    }
    let mut prompt = sections
        .iter()
        .map(|section| section.trim_end())
        .collect::<Vec<_>>()
        .join(SECTION_SEPARATOR);
    prompt.push('\n');
    Ok(prompt)
}

/// Between two sections: a blank line.
const SECTION_SEPARATOR: &str = "\n\n";

/// The sections of a first run, except the checkpoint.
fn first_sections(
    texts: &PromptTexts<'_>,
    input: &PromptInput<'_>,
    plan: PlanStart,
    publication: PublicationMode,
) -> Result<Vec<String>, ComposeError> {
    let context = Variables::new()
        .with("agent", input.agent)?
        .with("task", input.task.as_str())?
        .with("repo", input.repo.as_str())?
        .with("worktree", input.worktree.display().to_string())?
        .with("questions_file", input.questions_file.display().to_string())?
        .with("number", input.number.to_string())?;
    let mut sections = vec![texts.harness.render(HarnessPrompt::Context, &context)?];
    if let Some(section) = serena_section(input.kind, input.serena) {
        sections.push(texts.harness.render(section, &Variables::new())?);
    }
    match input.sandboxed {
        SandboxedRun::Sandboxed => sections.push(texts.harness.render(HarnessPrompt::Sandbox, &Variables::new())?),
        SandboxedRun::Unsandboxed => {}
    }
    sections.extend([
        texts
            .harness
            .render(role_prompt(input.role, publication), &Variables::new())?,
        texts.rules.render_for_repo(
            rules_prompt(input.role, input.tier),
            input.repo,
            &Variables::new(),
        )?,
    ]);
    if !input.brief.trim().is_empty() {
        let values = Variables::new().with("brief", input.brief)?;
        sections.push(texts.harness.render(HarnessPrompt::Brief, &values)?);
    }
    if let Some(item) = input.item {
        sections.extend(numbered_item_sections(texts, item)?);
        sections.extend(new_plan_section(texts, item, plan)?);
    }
    sections.extend(team_item_sections(texts, input.team_items, publication)?);
    Ok(sections)
}

/// What a run of `item` is told when its `plan` is closed: the plan starts anew; none when the plan goes on.
///
/// # Errors
/// [`ComposeError`] when the text does not take the item's number.
pub fn new_plan_section(texts: &PromptTexts<'_>, item: &Item, plan: PlanStart) -> Result<Option<String>, ComposeError> {
    match plan {
        PlanStart::Continued => Ok(None),
        PlanStart::Closed => {
            let values = Variables::new().with("item_id", item.id.to_string())?;
            Ok(Some(texts.harness.render(HarnessPrompt::PlanNewItem, &values)?))
        }
    }
}

/// The sections of the items of a team, for its coordinator: none when there are no items.
fn team_item_sections(
    texts: &PromptTexts<'_>,
    items: &[TeamItem<'_>],
    publication: PublicationMode,
) -> Result<Vec<String>, ComposeError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let text = match publication {
        PublicationMode::PerItem => HarnessPrompt::TeamItemsPerItem,
        PublicationMode::Integration => HarnessPrompt::TeamItems,
    };
    let mut sections = vec![texts.harness.render(text, &Variables::new())?];
    for TeamItem { item, assignee } in items {
        let who = assignee.map_or_else(|| NOBODY_HAS_IT.to_owned(), |name| format!("{name} works on it"));
        let values = Variables::new()
            .with("item_id", item.id.to_string())?
            .with("item_title", &item.title)?
            .with("item_description", &item.description)?
            .with("who", who)?;
        sections.push(texts.harness.render(HarnessPrompt::TeamItem, &values)?);
        if let Some(expected) = item.expected_numbered() {
            let values = Variables::new().with("expected", expected)?;
            sections.push(texts.harness.render(HarnessPrompt::ItemExpected, &values)?);
        }
        if let Some(checks) = item.checks_numbered() {
            let values = Variables::new().with("checks", checks)?;
            sections.push(texts.harness.render(HarnessPrompt::ItemChecks, &values)?);
        }
    }
    Ok(sections)
}

/// What a coordinator is told of an item no member works on: it is pending, in review or done.
const NOBODY_HAS_IT: &str = "nobody has it yet";

/// The sections of an item: the item itself, then its expected result and its checks, those it has, as the task list
/// wrote them: what a reviewer is given.
///
/// # Errors
/// [`ComposeError`] when a text does not take the values this function gives it.
pub fn item_sections(texts: &PromptTexts<'_>, item: &Item) -> Result<Vec<String>, ComposeError> {
    sections_of(texts, item, Numbering::Written)
}

/// The sections of an item as [`item_sections`] gives them, with each requirement written with its number (`R1`, `K1`)
/// so that a plan step can name it: what the agent that does the item is given.
///
/// # Errors
/// [`ComposeError`] when a text does not take the values this function gives it.
pub fn numbered_item_sections(texts: &PromptTexts<'_>, item: &Item) -> Result<Vec<String>, ComposeError> {
    sections_of(texts, item, Numbering::Numbered)
}

/// Whether the requirements of an item are shown with their numbers.
#[derive(Debug, Clone, Copy)]
enum Numbering {
    /// As the task list wrote them.
    Written,
    /// With their `R` and `K` numbers.
    Numbered,
}

/// The sections of `item`: the item itself, then its expected result and its checks, those it has.
fn sections_of(texts: &PromptTexts<'_>, item: &Item, numbering: Numbering) -> Result<Vec<String>, ComposeError> {
    let values = Variables::new()
        .with("item_id", item.id.to_string())?
        .with("item_title", &item.title)?
        .with("item_description", &item.description)?;
    let mut sections = vec![texts.harness.render(HarnessPrompt::Item, &values)?];
    let (expected, checks) = match numbering {
        Numbering::Written => (item.expected_result.clone(), item.checks.clone()),
        Numbering::Numbered => (item.expected_numbered(), item.checks_numbered()),
    };
    if let Some(expected) = expected {
        let values = Variables::new().with("expected", expected)?;
        sections.push(texts.harness.render(HarnessPrompt::ItemExpected, &values)?);
    }
    if let Some(checks) = checks {
        let values = Variables::new().with("checks", checks)?;
        sections.push(texts.harness.render(HarnessPrompt::ItemChecks, &values)?);
    }
    Ok(sections)
}

/// What a resumed run is told about its interruption.
fn resume_section(
    texts: &PromptTexts<'_>,
    reason: ResumeReason,
    session_prompt: Option<&Path>,
) -> Result<String, ComposeError> {
    let section = match reason {
        ResumeReason::Hang { after } => {
            let minutes = after.as_duration().as_secs() / SECS_PER_MINUTE;
            let values = Variables::new().with("minutes", minutes.to_string())?;
            texts.harness.render(HarnessPrompt::ResumeHang, &values)?
        }
        ResumeReason::Reported => {
            let path = session_prompt.map_or_else(String::new, |path| path.display().to_string());
            let values = Variables::new().with("session_prompt", path)?;
            texts.harness.render(HarnessPrompt::ResumeReported, &values)?
        }
        ResumeReason::Restart => texts.harness.render(HarnessPrompt::ResumeRestart, &Variables::new())?,
        ResumeReason::TurnLimit => texts
            .harness
            .render(HarnessPrompt::ResumeTurnLimit, &Variables::new())?,
        ResumeReason::NoStatus => texts.harness.render(HarnessPrompt::ResumeNoStatus, &Variables::new())?,
        ResumeReason::Limit => texts.harness.render(HarnessPrompt::ResumeLimit, &Variables::new())?,
        ResumeReason::CommitOrder { .. } => String::new(),
    };
    Ok(section)
}

/// Appends the coordinator's role section to the prompt of a reported resume: the daemon asks for it once, when the
/// coordinator has not had the role in its previous run.
///
/// # Errors
/// [`ComposeError`] when the role text does not render.
pub fn with_coordinator_role(prompt: String, texts: &PromptTexts<'_>) -> Result<String, ComposeError> {
    with_coordinator_role_for_publication(prompt, texts, PublicationMode::Integration)
}

/// [`with_coordinator_role`], with the role text of a team that publishes its items with `publication`.
///
/// # Errors
/// [`ComposeError`] when the role text does not render.
pub fn with_coordinator_role_for_publication(
    prompt: String,
    texts: &PromptTexts<'_>,
    publication: PublicationMode,
) -> Result<String, ComposeError> {
    let role = texts
        .harness
        .render(role_prompt(Role::Coordinator, publication), &Variables::new())?;
    let mut prompt = prompt;
    let kept = prompt.trim_end().len();
    prompt.truncate(kept);
    prompt.push_str(SECTION_SEPARATOR);
    prompt.push_str(role.trim_end());
    prompt.push('\n');
    Ok(prompt)
}

/// Seconds in a minute.
const SECS_PER_MINUTE: u64 = 60;

/// The text that tells an agent its role.
const fn role_prompt(role: Role, publication: PublicationMode) -> HarnessPrompt {
    match (role, publication) {
        (Role::Coordinator, PublicationMode::PerItem) => HarnessPrompt::RoleCoordinatorPerItem,
        (Role::Coordinator, PublicationMode::Integration) => HarnessPrompt::RoleCoordinator,
        (Role::Member, PublicationMode::PerItem) => HarnessPrompt::RoleMemberPerItem,
        (Role::Member, PublicationMode::Integration) => HarnessPrompt::RoleMember,
        (Role::Solo, _) => HarnessPrompt::RoleSolo,
        (Role::Worker, _) => HarnessPrompt::RoleWorker,
        (Role::Reviewer | Role::Investigator | Role::Security, _) => HarnessPrompt::RoleReviewer,
    }
}

/// The rules an agent works by: a reviewer the review rules, everyone else the developer rules of its tier.
const fn rules_prompt(role: Role, tier: Tier) -> PromptId {
    match (role, tier) {
        (Role::Reviewer, _) => PromptId::InvestigatorCodeReview,
        (Role::Investigator | Role::Security, _) => PromptId::InvestigatorRustDeveloper,
        (Role::Solo | Role::Coordinator | Role::Member | Role::Worker, Tier::Normal) => PromptId::AgentRustDeveloper,
        (Role::Solo | Role::Coordinator | Role::Member | Role::Worker, Tier::Worker) => {
            PromptId::WorkerAgentRustDeveloper
        }
        (Role::Solo | Role::Coordinator | Role::Member | Role::Worker, Tier::Investigator) => {
            PromptId::InvestigatorRustDeveloper
        }
    }
}

#[cfg(test)]
mod tests;
