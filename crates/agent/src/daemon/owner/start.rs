//! Making a queued task ready to run: what its run needs from the state and from the configuration.

use std::collections::BTreeMap;
use std::io;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::cli::{McpServerKind, RunMode, SessionId};
use agent_core::config::{
    AbsolutePath, CliArgs, CommandLine, Config, InvalidValue, ModelName, PublicationMode, SandboxMode,
};
use agent_core::decide::outcome::{NO_STATUS_RETRIES, consecutive_no_status};
use agent_core::history::RunWhy;
use agent_core::ids::{AgentName, BranchName, GenerateIdError, InvalidBranchName, InvalidName, RunId, TaskId};
use agent_core::kinds::{CliKind, Role};
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables};
use agent_core::state::{
    ItemPhase, ItemProgress, Member, Participant, PlanKeeping, PrNumber, Question, ReviewOutcome, Run, RunEnd,
    RunState, State, TaskRef, Team,
};
use agent_core::status::RunOutcome;
use agent_core::task_list::Item;
use agent_runtime::agentbus::AgentBus;
use agent_runtime::autopilot_prompts::AutopilotPrompts;
use agent_runtime::checks_prompts::ChecksPrompts;
use agent_runtime::clock::SharedClock;
use agent_runtime::git::CommitIdentity;
use agent_runtime::git::task::TaskGit;
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::prompts::PromptLoader;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::run::RunJob;
use agent_runtime::run::compose::{
    ComposeError, PlanStart, PromptInput, PromptKind, PromptTexts, ResumeReason, SandboxedRun, Serena, TeamItem,
    compose_with_plan_and_publication, with_coordinator_role_for_publication,
};
use agent_runtime::settings::Settings;
use agent_runtime::store::Home;
use agent_runtime::team_prompts::TeamPrompts;
use rand::{Rng, RngExt};

use super::OwnerError;
use super::briefing::{Briefed, LastMessage, MessageSource};
use super::round_state;
use super::rounds::{Addition, SectionError, sections_for_in};
use crate::daemon::questions::{self, QuestionsProblem, TextError};
use crate::daemon::team::{TeamPromptError, TeamRun, Why, agent_name, shape_with_answers_for_plan, task_branch};

/// Why a run cannot be made ready.
#[derive(Debug, thiserror::Error)]
pub(super) enum StartProblem {
    /// The task is not in the state: it was there a moment ago, so this is a mistake of the daemon.
    #[error("task {task} is not in the state")]
    NoSuchTask {
        /// The task.
        task: TaskId,
    },
    /// The agent of the task is not in the configuration.
    #[error("the agent {name} is not in the configuration (agents.toml): add it back, or stop the task")]
    AgentGone {
        /// The agent's name.
        name: String,
    },
    /// The worktree of the task is not there.
    #[error("the worktree {path:?} of the task cannot be used")]
    NoWorktree {
        /// The worktree.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The worktree is not a directory.
    #[error("the worktree {path:?} of the task is not a directory")]
    WorktreeNotDirectory {
        /// The worktree.
        path: PathBuf,
    },
    /// A path is not valid text or not an absolute path.
    #[error("the path {path:?} cannot be used")]
    Path {
        /// The path.
        path: PathBuf,
        /// What is wrong with it, if the text was refused.
        source: Option<InvalidValue>,
    },
    /// The question rounds of the task are used up.
    #[error("the task has no number of questions left")]
    NumbersExhausted,
    /// A saved split correction cannot be rendered.
    #[error("cannot render the split correction")]
    Split(#[from] super::split::ProposalError),
    /// The prompt cannot be composed.
    #[error("cannot compose the prompt")]
    Prompt(#[from] ComposeError),
    /// An ID cannot be made.
    #[error("cannot make the ID of the run")]
    Id(#[from] GenerateIdError),
    /// The repository of the task is not in the configuration any more.
    #[error("the repository {repo} is not in the configuration (agents.toml): add it back, or stop the task")]
    RepoGone {
        /// The repository.
        repo: String,
    },
    /// The questions file the human answered cannot be read.
    #[error("cannot read the answers of the human")]
    Answers(#[from] QuestionsProblem),
    /// What the task is told about its answers cannot be made.
    #[error("cannot make what the task is told about its answers")]
    AnswersText(#[from] TextError),
    /// What the team tells the run cannot be made.
    #[error("cannot make what the team tells the run")]
    Team(#[from] TeamPromptError),
    /// The name of an agent is not an agent name.
    #[error("the name of an agent is not an agent name")]
    Name(#[from] InvalidName),
    /// The branch of the task is not a branch name.
    #[error("the branch of the task is not a branch name")]
    Branch(#[from] InvalidBranchName),
    /// A session ID is not valid.
    #[error("a session ID is not valid")]
    Session(#[from] InvalidValue),
    /// What the autopilot adds to the prompt cannot be made.
    #[error("cannot make what the autopilot tells the run")]
    Autopilot(#[from] SectionError),
    /// The rounds the run works for cannot be told, so neither can whether it starts another item. Boxed because the
    /// error of the owner holds the problems of starting a run.
    #[error("cannot tell the rounds the run works for")]
    Rounds(#[source] Box<OwnerError>),
}

/// What a run is made ready from.
pub(super) struct Context<'a> {
    /// The state.
    pub(super) state: &'a State,
    /// The configuration and the secrets.
    pub(super) settings: &'a Settings,
    /// The run prompts.
    pub(super) texts: &'a HarnessPrompts,
    /// The texts of the teams.
    pub(super) team_texts: &'a TeamPrompts,
    /// The texts of the questions and their answers.
    pub(super) question_texts: &'a QuestionsPrompts,
    /// The rules.
    pub(super) rules: &'a PromptLoader,
    /// The home.
    pub(super) home: &'a Home,
    /// The clock the IDs are made from.
    pub(super) clock: &'a SharedClock,
    /// Why the task of a team starts a run now, if it is more than the plain continuation of the task.
    pub(super) why: Option<&'a Why>,
    /// The texts of the autopilot; `None` when the home has no autopilot.
    pub(super) autopilot: Option<&'a AutopilotPrompts>,
    /// The texts of the checks before a review; `None` when the home has no autopilot.
    pub(super) checks: Option<&'a ChecksPrompts>,
}

/// A run that is ready to start.
pub(super) struct Plan {
    /// The ID of the run.
    pub(super) run: RunId,
    /// The session to record when the run begins.
    pub(super) recorded_session: Option<agent_core::state::SessionId>,
    /// What the autopilot added to the prompt of the run, when it added anything: the findings of a fix pass, the request
    /// for a review. The history keeps the findings a team was sent from it.
    pub(super) addition: Option<String>,
    /// What the engine runs.
    pub(super) job: RunJob,
}

/// How the CLI of an agent is run.
struct AgentSetup {
    /// The CLI.
    cli: CliKind,
    /// The model.
    model: Option<ModelName>,
    /// The extra arguments.
    args: CliArgs,
    /// The model's context window in tokens, from the agent's `context`.
    context: Option<u64>,
    /// The most tokens the model writes in one answer, from the agent's `output`.
    output: Option<u64>,
}

/// Whether the run of `participant` is sandboxed: its agent's effective sandbox mode is not `off`.
pub(super) fn sandboxed_run(config: &Config, participant: &Participant) -> bool {
    let mode = match participant {
        Participant::Normal(name) | Participant::Worker(name) => config.sandbox_mode_of(name),
        Participant::Investigator(name) => config.sandbox_mode_of(&AgentName::from(name)),
    };
    mode != SandboxMode::Off
}

/// The CLI, model, arguments and window the configuration gives `participant`.
fn agent_setup(config: &Config, participant: &Participant) -> Option<AgentSetup> {
    match participant {
        Participant::Normal(name) | Participant::Worker(name) => config.agent(name).map(|agent| AgentSetup {
            cli: agent.cli,
            model: agent.model.clone(),
            args: agent.args.clone(),
            context: agent.context,
            output: agent.output,
        }),
        Participant::Investigator(name) => config.investigator(name).map(|agent| AgentSetup {
            cli: agent.cli,
            model: agent.model.clone(),
            args: agent.args.clone(),
            context: agent.context,
            output: agent.output,
        }),
    }
}

/// Context and shared [`TaskGit`] passed into [`plan`] by the owner.
pub(super) struct PlanEnv<'a> {
    /// Immutable daemon state, settings, and prompt catalogues.
    pub(super) ctx: &'a Context<'a>,
    /// Owner's shared bound-Git factory and sticky refusal registry.
    pub(super) task_git: &'a TaskGit,
}

/// Finishes the prompt of a run with answers from the human and the sections of the autopilot.
async fn compose_run_prompt(
    env: &PlanEnv<'_>,
    texts: &PromptTexts<'_>,
    found: &TaskRef<'_>,
    working: &Path,
    kind: PromptKind,
    prompt: String,
    zone: agent_core::local_time::Zone,
) -> Result<(String, Option<String>), StartProblem> {
    let ctx = env.ctx;
    if matches!(
        kind,
        PromptKind::Resume(ResumeReason::TurnLimit | ResumeReason::NoStatus | ResumeReason::CommitOrder { .. })
    ) && (ctx.why.is_none() || matches!(ctx.why, Some(Why::NoStatus | Why::CommitOrder { .. })))
    {
        Ok((prompt, None))
    } else {
        // Team wake-ups, answers and autopilot corrections can replace their input. A reported resume's
        // session reminder and changed assignment precede those notices even on those replacement paths.
        let (reported, prompt) = if kind == PromptKind::Resume(ResumeReason::Reported) {
            (Some(prompt), String::new())
        } else {
            (None, prompt)
        };
        let answers = answers_text(ctx, found.member, plan_start_of(ctx, found)?).await?;
        let prompt = team_prompt(ctx, texts, found, prompt, answers.as_deref())?;
        let (prompt, addition) = match ctx.autopilot {
            Some(autopilot) => match sections_for_in(ctx, env.task_git, autopilot, found, working, ctx.why, zone)
                .await?
            {
                Some(Addition::Append(sections)) => (format!("{}\n\n{sections}", prompt.trim_end()), Some(sections)),
                Some(Addition::Replace(text)) => (format!("{text}\n"), Some(text)),
                None => (prompt, None),
            },
            None => (prompt, None),
        };
        let prompt = match reported {
            Some(reported) => format!("{}\n\n{}", reported.trim_end(), prompt.trim_start()),
            None => prompt,
        };
        Ok((prompt, addition))
    }
}

/// What a run is told after its plan, around the prompt: the plan's rules and the reason of a send-back, a correction of
/// a split, the reason of a retry, the briefing of its new session, the size that ended the session before and its last
/// message.
///
/// # Errors
/// [`StartProblem`] when a text of the installation does not take the values given it.
async fn with_run_sections(
    env: &PlanEnv<'_>,
    found: &TaskRef<'_>,
    kind: PromptKind,
    prompt: String,
    briefing: Option<Briefed<'_>>,
    last_message: Option<&LastMessage>,
    zone: agent_core::local_time::Zone,
) -> Result<String, StartProblem> {
    let ctx = env.ctx;
    let (team, role, member, task) = (found.team, found.role, found.member, found.member.task());
    let prompt = with_plan(ctx, team, role, member, kind, prompt, plan_start_of(ctx, found)?)?;
    let prompt = super::split::with_correction(ctx.team_texts, team, role, prompt)?;
    // A run retried after its session reported FAILED without a tool call is told why, before its briefing.
    let prompt = match no_tool_call_note(ctx, member, member.agent())? {
        Some(note) => format!("{}\n\n{note}", prompt.trim_end()),
        None => prompt,
    };
    let prompt = match briefing {
        Some(briefed) => briefed
            .draft
            .render_reviewed(ctx.texts, task, &prompt, briefed.review, briefed.told)?,
        None => prompt,
    };
    let prompt = match super::findings::for_owner(ctx, env.task_git, found, zone).await {
        Some(section) => format!("{}\n\n{section}", prompt.trim_end()),
        None => prompt,
    };
    // A session that outgrew its agent's bound is said so before its briefing, with the size that ended it.
    let prompt = with_size_paragraph(ctx, member, prompt)?;
    with_last_message(ctx, prompt, last_message)
}

/// Whether the session of `member` was replaced because it outgrew its agent's bound, and its new session has not begun.
fn replaced_by_bound(member: &Member) -> bool {
    member
        .renewals()
        .is_some_and(|renewals| renewals.reason() == agent_core::decide::ladder::Trouble::ContextBound)
        && member.awaits_new_session()
}

/// The prompt with the size that ended the session before at its start, while a renewal for the bound is pending: the size
/// is the one the state keeps, so that a restart before the new session's first run still names it.
fn with_size_paragraph(ctx: &Context<'_>, member: &Member, prompt: String) -> Result<String, StartProblem> {
    let pending = member
        .renewals()
        .filter(|_| replaced_by_bound(member))
        .and_then(agent_core::state::Renewals::context_tokens);
    // The replacement is pending only for its first run: a resumed run after it has no paragraph of it.
    let unknown = replaced_by_bound(member);
    let paragraph = match pending {
        Some(tokens) => Some(super::briefing::context_paragraph(ctx.texts, tokens)?),
        // A renewal that keeps no size was made on a size nobody could read.
        None if unknown => Some(super::briefing::unknown_size_paragraph(ctx.texts)?),
        None => None,
    };
    Ok(match paragraph {
        Some(paragraph) => format!("{paragraph}\n\n{prompt}"),
        None => prompt,
    })
}

/// The prompt with the last message of the session before at its end, when the session is briefed with one.
fn with_last_message(
    ctx: &Context<'_>,
    prompt: String,
    last_message: Option<&LastMessage>,
) -> Result<String, StartProblem> {
    let Some(message) = last_message else {
        return Ok(prompt);
    };
    let (heading, cut_at) = match message.source {
        MessageSource::Outcome => (HarnessPrompt::BriefingLastMessage, None),
        MessageSource::History { cut_at } => (HarnessPrompt::BriefingLastMessageHistory, cut_at),
    };
    let mut text = format!(
        "{prompt}\n\n{}",
        super::briefing::last_message_paragraph(ctx.texts, heading, &message.text)?
    );
    if let Some(limit) = cut_at {
        text.push_str("\n\n");
        text.push_str(&super::briefing::message_cut_paragraph(ctx.texts, limit)?);
    }
    Ok(text)
}

/// The note that tells a run retried after its session reported FAILED without a tool call why it starts again,
/// appended before its briefing; `None` for every other run.
fn no_tool_call_note(
    ctx: &Context<'_>,
    member: &Member,
    participant: &Participant,
) -> Result<Option<String>, StartProblem> {
    let retried = member
        .renewals()
        .is_some_and(|renewals| renewals.reason() == agent_core::decide::ladder::Trouble::NoToolCall)
        && member.awaits_new_session();
    if !retried {
        return Ok(None);
    }
    let values = Variables::new()
        .with("agent", participant.name())
        .map_err(ComposeError::from)?;
    let note = ctx
        .texts
        .render(HarnessPrompt::NoToolCall, &values)
        .map_err(ComposeError::from)?;
    Ok(Some(note))
}

/// The prompt of a run that resumes a session after a cut for ignoring the reminder to commit: the order, a text of the
/// team catalog, in place of what the module of the prompts composed (nothing); any other prompt as it is.
///
/// # Errors
/// [`StartProblem::Team`] when the text of the order does not take its values.
fn with_commit_order(ctx: &Context<'_>, kind: PromptKind, prompt: String) -> Result<String, StartProblem> {
    match kind {
        PromptKind::Resume(ResumeReason::CommitOrder { lines, minutes }) => {
            let order = crate::daemon::team::commit_order(ctx.team_texts, lines, minutes)?;
            Ok(format!("{}\n", order.trim_end()))
        }
        PromptKind::First
        | PromptKind::Resume(
            ResumeReason::Hang { .. }
            | ResumeReason::Reported
            | ResumeReason::Restart
            | ResumeReason::Limit
            | ResumeReason::TurnLimit
            | ResumeReason::NoStatus,
        ) => Ok(prompt),
    }
}

/// Makes the run of `task` ready; the first run of a new session the ladder started it in is given `briefing`.
///
/// # Errors
/// [`StartProblem`].
#[expect(
    clippy::too_many_lines,
    reason = "the steps that build a run's prompt and job read as one sequence"
)]
pub(super) async fn plan(
    env: &PlanEnv<'_>,
    zone: agent_core::local_time::Zone,
    rng: &mut impl Rng,
    task: &TaskId,
    briefing: Option<Briefed<'_>>,
    last_message: Option<&LastMessage>,
    previous_role: Option<Role>,
) -> Result<Plan, StartProblem> {
    let ctx = env.ctx;
    let found = ctx
        .state
        .find_task(task)
        .ok_or_else(|| StartProblem::NoSuchTask { task: task.clone() })?;
    let (team, role, member) = (found.team, found.role, found.member);
    let participant = member.agent();
    let config = &ctx.settings.config;
    let setup = agent_setup(config, participant).ok_or_else(|| StartProblem::AgentGone {
        name: participant.name().to_owned(),
    })?;
    let working = ctx.home.worktree_dir(team.repo(), task);
    check_directory(&working).await?;
    let working_dir = absolute(&working)?;
    let number = next_number(member).ok_or(StartProblem::NumbersExhausted)?;
    let questions_file = ctx.home.run_questions_file(task, number);
    // A deliberate review retry gets a fresh session even when a signal left no exit code. Ordinary daemon-cut
    // recovery keeps its restart session, and neither case records a ladder renewal.
    let session = if role == Role::Reviewer
        && matches!(
            member.runs().last().map(Run::state),
            Some(RunState::Ended {
                end: RunEnd::NoStatus { exit_code },
                ..
            }) if exit_code.is_some() || matches!(ctx.why, Some(Why::Review | Why::Security | Why::SecurityReport(_)))
        ) {
        None
    } else {
        member
            .last_session()
            .map(|session| SessionId::from_str(session.as_str()))
            .transpose()?
    };
    // A session above its agent's bound is replaced: its next run is a whole new session, whatever the run before ended as.
    let kind = if replaced_by_bound(member) {
        PromptKind::First
    } else if let (Some(Why::CommitOrder { lines, minutes }), Some(_)) = (ctx.why, &session) {
        // The order is for the session that was cut: it goes on in it.
        PromptKind::Resume(ResumeReason::CommitOrder {
            lines: *lines,
            minutes: *minutes,
        })
    } else if ctx.why == Some(&Why::NoStatus) {
        PromptKind::Resume(ResumeReason::NoStatus)
    } else {
        prompt_kind_for_role(role, member, session.as_ref(), config)
    };
    let item = assigned_item(team, participant);
    let item_changed = assigned_item_changed(member, team, item);
    let session_prompt = ctx.home.session_prompt_copy_file(task);
    let team_items = if role == Role::Coordinator {
        items_of_team(team)
    } else {
        Vec::new()
    };
    // The servers come before the prompt: the section on finding code with Serena follows the servers this run gets, not
    // the configuration of the home.
    let mcp_servers = mcp_servers(ctx, team, member, role, &working, &work_branch(team, member)?)?;
    let input = PromptInput {
        kind,
        agent: participant.name(),
        tier: participant.tier(),
        role,
        task,
        repo: team.repo(),
        worktree: &working,
        questions_file: &questions_file,
        number,
        brief: team.task_list().list().brief(),
        item,
        item_changed,
        session_prompt: Some(&session_prompt),
        team_items: &team_items,
        // Checkpoints live on the agentbus, which a team's life (the next item) creates: none yet.
        checkpoint: None,
        serena: Serena::of(&mcp_servers),
        sandboxed: SandboxedRun::from_flag(sandboxed_run(config, participant)),
    };
    let texts = PromptTexts {
        harness: ctx.texts,
        rules: ctx.rules,
    };
    let prompt = compose_with_due_role(
        &texts,
        &input,
        previous_role,
        composed_plan_start(ctx, &found, kind)?,
        team.publication(),
    )?;
    let prompt = with_commit_order(ctx, kind, prompt)?;
    let (prompt, addition) = compose_run_prompt(env, &texts, &found, &working, kind, prompt, zone).await?;
    let prompt = with_run_sections(env, &found, kind, prompt, briefing, last_message, zone).await?;
    let run = RunId::generate(ctx.clock, rng)?;
    let (mode, recorded_session) = if let Some(session_id) = session {
        (RunMode::Resume { session_id }, member.last_session().cloned())
    } else {
        let session_id = new_session_id(rng)?;
        // Only Claude Code lets the caller name the session; the others report their own when they end.
        let recorded = if setup.cli == CliKind::Claude {
            Some(agent_core::state::SessionId::from_str(session_id.as_str())?)
        } else {
            None
        };
        (RunMode::New { session_id }, recorded)
    };
    let identity = CommitIdentity::for_agent(config.git(), &participant.name().parse()?);
    Ok(Plan {
        run: run.clone(),
        recorded_session,
        addition,
        job: RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: task.clone(),
            run,
            cli: setup.cli,
            model: setup.model,
            extra_args: setup.args,
            mode,
            prompt,
            working_dir,
            identity,
            mcp_servers,
            context: setup.context,
            output: setup.output,
        },
    })
}

/// `prompt` with what the run is told of its task's plan: the rules on a first prompt where the task's runs are held to
/// a plan (a task this version made, of a role of `[plan] roles`, with `bounces` above 0), and the reason of a send-back
/// that waits for a run.
fn with_plan(
    ctx: &Context<'_>,
    team: &Team,
    role: Role,
    member: &Member,
    kind: PromptKind,
    prompt: String,
    plan: PlanStart,
) -> Result<String, ComposeError> {
    // The bounces and the roles a repository plans belong to it: its rules file holds its own ones.
    let policy = ctx.settings.config_for(team.repo()).plan();
    let keeping = member.plan();
    let mut sections = Vec::new();
    if kind == PromptKind::First && keeping.is_some() && policy.bounces() > 0 && policy.roles().contains(&role) {
        sections.push(ctx.texts.render(HarnessPrompt::Plan, &Variables::new())?);
    }
    // A run that starts another item is told nothing of the item before: its corrections and notices belong to a plan
    // that is closed, and the keeping is only reset when the run begins, after this prompt is made.
    let carried = plan == PlanStart::Continued;
    if let Some(reason) = keeping.and_then(PlanKeeping::pending).filter(|_| carried) {
        sections.push(super::plan::correction_for_task(
            ctx.texts,
            ctx.home,
            member.task(),
            reason,
            keeping.map_or(&[][..], PlanKeeping::seeded_steps),
            keeping.map_or(&[][..], PlanKeeping::lost_titles),
        )?);
    }
    for (step, command) in member.plan_refused_gate().iter().filter(|_| carried) {
        let variables = Variables::new()
            .with("step", step.to_string())?
            .with("command", command.as_str())?;
        sections.push(ctx.texts.render(HarnessPrompt::PlanGateRefused, &variables)?);
    }
    if sections.is_empty() {
        return Ok(prompt);
    }
    let added = sections
        .iter()
        .map(|section| section.trim_end())
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(format!("{}\n\n{added}\n", prompt.trim_end()))
}

/// The questions the human answered and no run has read since: the last questions are answered, and the latest run
/// that read its prompt ended asking, or they are the answers about the task's plan that no run was given yet. A run
/// that did not read it (it crashed, was stopped, hung, hit a limit) leaves the answers to the next one. It is worked out from the state, so that it holds after a restart.
fn answered_questions(member: &Member) -> Option<&Question> {
    let question = member.questions().last().filter(|question| !question.is_open())?;
    // The question about the plan was put by the harness after a run that ended done: no run asked it.
    if member.plan().and_then(PlanKeeping::unread_answers) == Some(question.number()) {
        return Some(question);
    }
    for run in member.runs().iter().rev() {
        match run.state() {
            RunState::Ended {
                end: RunEnd::Reported {
                    outcome: RunOutcome::Questions,
                },
                ..
            } => return Some(question),
            // The agent said something to the end: it had the answers, if it was given them.
            RunState::Ended {
                end: RunEnd::Reported { .. } | RunEnd::NoStatus { exit_code: Some(0) },
                ..
            } => return None,
            RunState::Ended {
                end:
                    RunEnd::NoStatus {
                        exit_code: None | Some(_),
                    }
                    | RunEnd::QuotaExhausted { .. }
                    | RunEnd::RateLimited
                    | RunEnd::TurnLimit
                    | RunEnd::Hung
                    | RunEnd::Stopped,
                ..
            }
            | RunState::Running => {}
        }
    }
    None
}

/// What the human answered to the questions the last run asked, the way the run is told; `None` when there are no
/// such questions.
async fn answers_text(ctx: &Context<'_>, member: &Member, plan: PlanStart) -> Result<Option<String>, StartProblem> {
    let pending_split = ctx.state.find_task(member.task()).and_then(|found| {
        let question = member.questions().last().filter(|q| !q.is_open())?;
        let unread = member.runs().last().is_some_and(|run| run.started_at() <= question.asked_at());
        (unread && found.team.items().iter().any(|item| {
            found.team.split_proposal(item.id()).is_some_and(|saved| matches!(saved.stage(), agent_core::state::split::keeping::ProposalStage::Asked { question: number } if *number == question.number()))
        })).then_some(question)
    });
    // The answers about the plan of the item before are not told to the first run of the next one.
    let about_closed_plan = |question: &&Question| {
        plan == PlanStart::Closed && member.plan().and_then(PlanKeeping::unread_answers) == Some(question.number())
    };
    let Some(question) = answered_questions(member)
        .filter(|question| !about_closed_plan(question))
        .or(pending_split)
    else {
        return Ok(None);
    };
    let loaded = questions::read(&ctx.home.questions_file(member.task(), question.number())).await?;
    let answers = questions::answers_prompt(&loaded.file, question.number(), ctx.question_texts)?;
    Ok(Some(answers))
}

/// The prompt of a run that is shaped by the team the task is in, and told the `answers` of the human; a task without a
/// team keeps `composed`, with the answers.
fn team_prompt(
    ctx: &Context<'_>,
    texts: &PromptTexts<'_>,
    found: &TaskRef<'_>,
    composed: String,
    answers: Option<&str>,
) -> Result<String, StartProblem> {
    let (team, member) = (found.team, found.member);
    let base = ctx
        .settings
        .config
        .repo(team.repo())
        .map(|repo| repo.base_branch.clone())
        .ok_or_else(|| StartProblem::RepoGone {
            repo: team.repo().to_string(),
        })?;
    let branch = work_branch(team, member)?;
    Ok(shape_with_answers_for_plan(
        ctx.team_texts,
        texts,
        &TeamRun {
            team,
            role: found.role,
            branch: &branch,
            base: &base,
            why: ctx.why,
            new_session: member.last_session().is_none(),
        },
        composed,
        answers,
        plan_start_of(ctx, found)?,
    )?)
}

/// Whether the run of the task of `found` that is made ready starts another item (or the next part of a split) than
/// the task's previous run worked on: then its plan starts anew.
///
/// # Errors
/// [`StartProblem::Rounds`] when the rounds of the run cannot be told.
fn plan_start_of(ctx: &Context<'_>, found: &TaskRef<'_>) -> Result<PlanStart, StartProblem> {
    let task = found.member.task();
    let rounds =
        round_state::rounds_for(ctx.state, task, ctx.why).map_err(|source| StartProblem::Rounds(Box::new(source)))?;
    Ok(if found.team.starts_another_item(task, &rounds) {
        PlanStart::Closed
    } else {
        PlanStart::Continued
    })
}

/// The plan start the composed prompt of a run of `kind` is told: a resumed run that is given its item anew is told by
/// the team's assignment section, which names it, so that the notice is not made twice.
///
/// # Errors
/// [`StartProblem::Rounds`] when the rounds of the run cannot be told.
fn composed_plan_start(ctx: &Context<'_>, found: &TaskRef<'_>, kind: PromptKind) -> Result<PlanStart, StartProblem> {
    let assignment_tells =
        kind == PromptKind::Resume(ResumeReason::Reported) && matches!(ctx.why, Some(Why::Assigned(_)));
    if assignment_tells {
        return Ok(PlanStart::Continued);
    }
    plan_start_of(ctx, found)
}

/// Checks that `path` is a directory.
async fn check_directory(path: &std::path::Path) -> Result<(), StartProblem> {
    match tokio::fs::metadata(path).await {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(StartProblem::WorktreeNotDirectory {
            path: path.to_path_buf(),
        }),
        Err(source) => Err(StartProblem::NoWorktree {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// `path` as an absolute path.
fn absolute(path: &std::path::Path) -> Result<AbsolutePath, StartProblem> {
    let text = path.to_str().ok_or_else(|| StartProblem::Path {
        path: path.to_path_buf(),
        source: None,
    })?;
    AbsolutePath::from_str(text).map_err(|source| StartProblem::Path {
        path: path.to_path_buf(),
        source: Some(source),
    })
}

/// The number of the questions the task would ask next.
pub(super) fn next_number(member: &Member) -> Option<NonZeroU32> {
    u32::try_from(member.questions().len())
        .ok()
        .and_then(|asked| asked.checked_add(1))
        .and_then(NonZeroU32::new)
}

/// Selects the resume prompt for the role that owns the task.
fn prompt_kind_for_role(role: Role, member: &Member, session: Option<&SessionId>, config: &Config) -> PromptKind {
    let kind = prompt_kind(member, session, config);
    if matches!(role, Role::Worker | Role::Reviewer) && kind == PromptKind::Resume(ResumeReason::NoStatus) {
        return PromptKind::First;
    }
    kind
}

/// What the prompt of the next run tells: the whole task, or what interrupted the session it resumes.
fn prompt_kind(member: &Member, session: Option<&SessionId>, config: &Config) -> PromptKind {
    if session.is_none() || replaced_by_bound(member) {
        return PromptKind::First;
    }
    let last_end = member.runs().last().and_then(|run| match run.state() {
        RunState::Ended { end, .. } => Some(end),
        RunState::Running => None,
    });
    match last_end {
        Some(RunEnd::NoStatus { exit_code: None }) => PromptKind::Resume(ResumeReason::Restart),
        Some(RunEnd::NoStatus { exit_code: Some(_) }) if consecutive_no_status(member.runs()) <= NO_STATUS_RETRIES => {
            PromptKind::Resume(ResumeReason::NoStatus)
        }
        Some(RunEnd::Hung) => PromptKind::Resume(ResumeReason::Hang {
            after: config.watchdog().hang_minutes,
        }),
        Some(RunEnd::QuotaExhausted { .. } | RunEnd::RateLimited) => PromptKind::Resume(ResumeReason::Limit),
        Some(RunEnd::TurnLimit) => PromptKind::Resume(ResumeReason::TurnLimit),
        Some(RunEnd::Reported { .. }) => PromptKind::Resume(ResumeReason::Reported),
        // Stops and exhausted no-status retries get the whole task again.
        Some(RunEnd::NoStatus { exit_code: Some(_) } | RunEnd::Stopped) | None => PromptKind::First,
    }
}

/// Whether a run gives its coordinator the role section: only a reported resume of a coordinator whose previous run in
/// this daemon was not as coordinator (a solo that grew into a team, or any coordinator after a daemon restart).
fn coordinator_role_due(kind: PromptKind, role: Role, previous: Option<Role>) -> bool {
    kind == PromptKind::Resume(ResumeReason::Reported)
        && role == Role::Coordinator
        && previous != Some(Role::Coordinator)
}

/// The prompt of a run, made by [`compose_with_plan_and_publication`], with the coordinator's role section when the run
/// is due it.
///
/// # Errors
/// [`ComposeError`] when a text does not render.
fn compose_with_due_role(
    texts: &PromptTexts<'_>,
    input: &PromptInput<'_>,
    previous_role: Option<Role>,
    plan: PlanStart,
    publication: PublicationMode,
) -> Result<String, ComposeError> {
    let prompt = compose_with_plan_and_publication(texts, input, plan, publication)?;
    if coordinator_role_due(input.kind, input.role, previous_role) {
        with_coordinator_role_for_publication(prompt, texts, publication)
    } else {
        Ok(prompt)
    }
}

/// Whether the assignment differs from the last round of the previous run; no round needs the item again.
fn assigned_item_changed(member: &Member, team: &Team, item: Option<&Item>) -> bool {
    member
        .runs()
        .last()
        .and_then(|run| run.rounds().last())
        .and_then(|round| team.round(round))
        .is_none_or(|round| round.item() != item.map(|item| item.id))
}

/// The item of the team that `participant` is working on, if it has one.
pub(super) fn assigned_item<'a>(team: &'a Team, participant: &Participant) -> Option<&'a Item> {
    team.items().iter().find_map(|progress| match progress.phase() {
        ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. }
            if assignee.as_str() == participant.name() =>
        {
            team.task_list().list().item(progress.id())
        }
        ItemPhase::Pending
        | ItemPhase::InProgress { .. }
        | ItemPhase::InReview { .. }
        | ItemPhase::Fixing { .. }
        | ItemPhase::Approved { .. }
        | ItemPhase::Done { .. } => None,
    })
}

/// Every item of the task list of `team`, with the member that works on it now: what its coordinator is given.
fn items_of_team(team: &Team) -> Vec<TeamItem<'_>> {
    team.items()
        .iter()
        .filter_map(|progress| {
            let assignee = match progress.phase() {
                ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => Some(assignee.as_str()),
                ItemPhase::Pending
                | ItemPhase::InReview { .. }
                | ItemPhase::Approved { .. }
                | ItemPhase::Done { .. } => None,
            };
            team.task_list()
                .list()
                .item(progress.id())
                .map(|item| TeamItem { item, assignee })
        })
        .collect()
}

/// The branch `member` works on: the branch of its item, or the branch its task started on.
pub(super) fn work_branch(team: &Team, member: &Member) -> Result<BranchName, StartProblem> {
    let item_branch = team.items().iter().find_map(|progress| match progress.phase() {
        ItemPhase::InProgress { assignee, branch } | ItemPhase::Fixing { assignee, branch, .. }
            if assignee.as_str() == member.agent().name() =>
        {
            Some(branch.clone())
        }
        ItemPhase::Pending
        | ItemPhase::InProgress { .. }
        | ItemPhase::InReview { .. }
        | ItemPhase::Fixing { .. }
        | ItemPhase::Approved { .. }
        | ItemPhase::Done { .. } => None,
    });
    if let Some(branch) = item_branch {
        return Ok(branch);
    }
    // A task's own branch is named after its first agent: an agent that took the task over works on that branch.
    Ok(task_branch(&agent_name(member.bus_agent())?, member.task())?)
}

/// A session ID in the form of a version 4 UUID, which Claude Code accepts for `--session-id`.
pub(super) fn new_session_id(rng: &mut impl Rng) -> Result<SessionId, InvalidValue> {
    let mut bytes: [u8; 16] = rng.random();
    // The version (4) and the variant (RFC 4122) of a UUID.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    let mut text = String::with_capacity(UUID_LEN);
    for (index, digit) in hex.chars().enumerate() {
        if UUID_DASHES.contains(&index) {
            text.push('-');
        }
        text.push(digit);
    }
    SessionId::from_str(&text)
}

/// The length of a UUID in text.
const UUID_LEN: usize = 36;

/// The positions of the hex digits of a UUID before which a dash stands.
const UUID_DASHES: [usize; 4] = [8, 12, 16, 20];

/// Whether a run of `role` keeps a plan: its role is one of `[plan] roles`. The tier says nothing here: an investigator
/// that coordinates or is a member keeps that role's plan.
pub(super) fn keeps_plan(roles: &[Role], role: Role) -> bool {
    roles.contains(&role)
}

/// The MCP servers of the run of `member`'s task: the agentbus, and Serena when the configuration has it. On the bus the
/// run acts under the current holder after bus replacement, with the tier of the agent that runs. The original holder
/// still determines the Git branch. A role that keeps a plan is given the plan file of its worktree.
fn mcp_servers(
    ctx: &Context<'_>,
    team: &Team,
    member: &Member,
    role: Role,
    working: &std::path::Path,
    branch: &BranchName,
) -> Result<BTreeMap<McpServerKind, CommandLine>, StartProblem> {
    let binaries = ctx.settings.config.binaries();
    let home = absolute(ctx.home.root())?;
    let bus_dir = AgentBus::new(binaries.agentbus.clone(), home).bus_dir();
    let task = member.task();
    let text = |path: &std::path::Path| {
        path.to_str().map(str::to_owned).ok_or_else(|| StartProblem::Path {
            path: path.to_path_buf(),
            source: None,
        })
    };
    let mut words = vec![
        text(binaries.agentbus.as_path())?,
        "serve".to_owned(),
        "--agent".to_owned(),
        member.agent().name().to_owned(),
        "--task".to_owned(),
        task.to_string(),
        "--task-dir".to_owned(),
        text(&ctx.home.task_dir(task))?,
        "--repo".to_owned(),
        team.repo().to_string(),
        "--worktree".to_owned(),
        text(working)?,
        "--branch".to_owned(),
        branch.to_string(),
        "--team".to_owned(),
        team.id().to_string(),
        "--home".to_owned(),
        text(ctx.home.root())?,
        "--dir".to_owned(),
        text(&bus_dir)?,
    ];
    let workers = ctx.settings.config.worker_agents();
    if !workers.is_empty() {
        words.extend([
            "--workers".to_owned(),
            workers
                .iter()
                .map(agent_core::ids::AgentName::as_str)
                .collect::<Vec<_>>()
                .join(","),
        ]);
    }
    // `working` is UTF-8 (`text` above), so the plan file under it is too.
    words.extend(plan_flag::bus_words(
        role,
        // The roles a repositories plans belong to it: its rules file holds its own ones.
        ctx.settings.config_for(team.repo()).plan().roles(),
        member.agent().tier(),
        working,
    ));
    let mut servers = BTreeMap::new();
    if !crate::daemon::review::independent_first_review(team, task)
        && crate::daemon::review::pending_opinion(team, task).is_none()
    {
        servers.insert(McpServerKind::Agentbus, CommandLine::try_from(words)?);
    }
    if let Some(serena) = &binaries.serena {
        let words = vec![
            text(serena.as_path())?,
            "start-mcp-server".to_owned(),
            "--project".to_owned(),
            text(working)?,
            "--open-web-dashboard".to_owned(),
            "false".to_owned(),
        ];
        servers.insert(McpServerKind::Serena, CommandLine::try_from(words)?);
    }
    Ok(servers)
}

mod plan_flag;

#[cfg(test)]
mod sandbox_tests;
#[cfg(test)]
mod tests;

/// The pull request of the review `task` has pending and how many fix passes its item had when it was asked: the pass of
/// that review, `0` for the first.
pub(super) fn pending_review(team: &Team, task: &TaskId) -> Option<(PrNumber, u32)> {
    team.items().iter().find_map(|progress| {
        let ItemPhase::InReview { pr, reviews } = progress.phase() else {
            return None;
        };
        reviews
            .iter()
            .any(|review| review.task == *task && matches!(review.outcome, ReviewOutcome::Pending))
            .then(|| {
                (
                    pr.number,
                    u32::try_from(progress.completed_review_passes()).unwrap_or(u32::MAX),
                )
            })
    })
}

/// How many fix passes `progress` has had; a count that does not fit a `u32` is the largest one.
fn fix_passes(progress: &ItemProgress) -> u32 {
    u32::try_from(progress.fix_passes().len()).unwrap_or(u32::MAX)
}

/// The number of the fix pass the lead of `team` is given: the most fix passes any item that is being fixed has had.
fn fix_pass_number(team: &Team) -> Option<NonZeroU32> {
    team.items()
        .iter()
        .filter(|progress| matches!(progress.phase(), ItemPhase::Fixing { .. }))
        .map(fix_passes)
        .max()
        .and_then(NonZeroU32::new)
}

/// Why the run of `task` starts, as the history says it: what the team told the owner (`why`), or — for a plain
/// continuation of the task — what the state says of the runs it had.
pub(super) fn run_why(state: &State, task: &TaskId, why: Option<&Why>) -> RunWhy {
    let Some(found) = state.find_task(task) else {
        tracing::warn!(
            event = LogEvent::HistoryRecordIncomplete.as_str(),
            task = %task,
            "the task of a new run is not in the state: recording its reason as continuation"
        );
        return RunWhy::Continuation;
    };
    let (team, member) = (found.team, found.member);
    if let Some((id, _, opinion)) = crate::daemon::review::pending_opinion(team, task)
        && let Some(item) = team.item(id)
        && let agent_core::state::ItemPhase::Fixing { pr, .. } = item.phase()
    {
        return RunWhy::SecondOpinion {
            pr: pr.number,
            pass: opinion.request.pass.get(),
        };
    }
    match why {
        // A lead woken because its team sleeps is woken, as by a message: the history has one reason for both.
        Some(Why::Woken | Why::Asleep(_)) => RunWhy::WakeUp,
        Some(Why::Assigned(item)) => RunWhy::Item { item: *item },
        Some(Why::Delegated(request)) => RunWhy::Request {
            asked_by: state
                .find_task(&request.from_task)
                .and_then(|asking| asking.member.runs().last().map(|run| run.id().clone())),
        },
        Some(Why::Review) => review_why(team, task),
        Some(Why::VerdictMissing | Why::ReviewFormat(_)) => RunWhy::VerdictMissing,
        Some(Why::FixPass) => fix_pass_number(team).map_or_else(
            || {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    team = %team.id(),
                    task = %task,
                    "no item of the team is in a fix pass: recording the run's reason as continuation"
                );
                RunWhy::Continuation
            },
            |number| RunWhy::FixPass { number },
        ),
        Some(Why::AskHuman) => RunWhy::AskHuman,
        // The gate is one of the checks a round passes before its review: the history has one reason for both.
        Some(Why::Checks | Why::Gate(_)) => RunWhy::Checks,
        // The history has no reason of its own for a merge conflict: the lead is told of it in a continuation.
        Some(Why::NoStatus | Why::MergeConflict | Why::Security | Why::SecurityReport(_) | Why::CommitOrder { .. }) => {
            RunWhy::Continuation
        }
        None if matches!(
            member.runs().last().map(Run::state),
            Some(RunState::Ended {
                end: RunEnd::TurnLimit,
                ..
            })
        ) =>
        {
            RunWhy::TurnLimit
        }
        None if found.role == Role::Reviewer => review_why(team, task),
        None if answered_questions(member).is_some() => RunWhy::Answers,
        None => match member.runs().last().map(Run::state) {
            None => RunWhy::FirstRun,
            Some(RunState::Ended {
                end: RunEnd::Stopped, ..
            }) => RunWhy::ResumedByHuman,
            Some(RunState::Ended { .. } | RunState::Running) => RunWhy::Continuation,
        },
    }
}

/// The reason of a reviewer's run: the review of the pull request it has pending.
fn review_why(team: &Team, task: &TaskId) -> RunWhy {
    pending_review(team, task).map_or_else(
        || {
            tracing::warn!(
                event = LogEvent::HistoryRecordIncomplete.as_str(),
                team = %team.id(),
                task = %task,
                "the reviewer has no pending review in the state: recording the run's reason as continuation"
            );
            RunWhy::Continuation
        },
        |(pr, pass)| RunWhy::Review { pr, pass },
    )
}
