//! The owner's side of the plan of a task (`.agent/plan.md`, see `docs/plan.md`): what the daemon does with it at the
//! end of a run.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use agent_core::config::{AbsolutePath, InvalidValue, PublicationMode, RepoName};
use agent_core::decide::last_step::names_option_a;
use agent_core::decide::plan::{
    DoneEnds, PlanFacts, PlanRead, PlanVerdict, another_item, decide_plan_for_item, done_ends_with, lost_titles,
};
use agent_core::ids::RunId;
use agent_core::ids::{AgentName, BranchName, InvalidName, ItemId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::plan::Check;
use agent_core::plan::judge::{CheckRun, JudgementState, check_run, steps_to_judge_with};
use agent_core::plan::{PLAN_FILE, Plan, PlanError, Step, StepState, parse_plan};
use agent_core::prompt::{HarnessPrompt, TeamPrompt, Variables, VariablesError};
use agent_core::protocol::PlanStepSummary;
use agent_core::questions::{Entry, QuestionsFile, Verdict, quote};
use agent_core::repo_path::{InvalidRepoPath, RepoPath};
use agent_core::state::CommitId;
use agent_core::state::{ItemProgress, LostTitle, PlanFault, PlanKeeping, PlanReason, PlanStage, SeededStep};
use agent_core::state::{RunEnd, RunState, Team, Timestamp};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_core::task_list::MAX_TASK_LIST_BYTES;
use agent_core::task_list::requirements::RequirementId;
use agent_runtime::clock::SharedClock;
use agent_runtime::git::{CommitIdentity, GitError, Revision, Untracked};
use agent_runtime::harness_prompts::{HarnessPrompts, RenderTextError};
use agent_runtime::history::{
    History, JudgementRecord, PlanRead as HistoryPlanRead, PlanRecord, ReadError, Reader, log_decision,
};
use agent_runtime::plan::check::{
    CheckContext, CheckError, JudgementResult, LOCK_WAIT_NOT_JUDGED, execute_command_check_with_lock_limit,
    execute_step_check, execute_verified_command_check, execute_verified_step_check, recover_checks,
};
use agent_runtime::process::error_chain;
use agent_runtime::run::compose::ComposeError;
use agent_runtime::store::Home;
use agent_runtime::test_lock::{TEST_LOCK_MARK_VARIABLE, TEST_LOCK_PRIORITY_VARIABLE, TEST_LOCK_WAIT_VARIABLE};
use agent_runtime::text_file::{ReplaceError, TextFileError, read_text_file, replace_text_file};
use tracing::instrument::WithSubscriber;

use agent_runtime::agentbus::{Outgoing, Recipient};

use super::check_checkout::{self, CheckoutSettings, JudgedCheckout, JudgedCheckoutError};
use super::start::{assigned_item, next_number};
use super::{FinishedRun, Located, Owner, OwnerError};
use crate::daemon::settle::Settled;
use crate::daemon::team::task_branch;

/// Why the plan of a task cannot be taken out of its branch.
#[derive(Debug, thiserror::Error)]
enum OutOfDeliveryError {
    /// The task's team is not in the state.
    #[error("the team {team} is not in the state")]
    TeamGone {
        /// The team.
        team: TeamId,
    },
    /// The worktree's path cannot be given to git.
    #[error("the worktree {path:?} cannot be named to git")]
    Worktree {
        /// The worktree.
        path: PathBuf,
        /// Why it is not an absolute UTF-8 path; `None` when it is not UTF-8.
        #[source]
        source: Option<InvalidValue>,
    },
    /// The agent's name in the state is not a name of an agent.
    #[error("the agent {name:?} cannot commit")]
    Agent {
        /// The name.
        name: String,
        /// What is wrong with it.
        source: InvalidName,
    },
    /// The plan's path is not a path of the repository.
    #[error("the plan's path cannot be given to git")]
    PlanPath(#[source] InvalidRepoPath),
    /// Whether the plan's file is in the worktree cannot be found out.
    #[error("cannot look for the plan {path:?}")]
    Look {
        /// The plan's file.
        path: PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
    /// The task's repository is not in the configuration.
    #[error("the repository {repo} is not in the configuration")]
    RepoGone {
        /// The repository.
        repo: RepoName,
    },
    /// Git failed.
    #[error("git cannot take the plan out of the branch")]
    Git(#[source] GitError),
}

/// What became of a plan at the end of a run, as far as its branch goes.
#[derive(Debug)]
enum Kept {
    /// What git did with it: nothing, or out of the index, or out of the branch.
    Untracked(Untracked),
    /// The repository's base branch tracks the plan: it is left as it is.
    OnTheBase,
}

/// The subject of the commit that takes a plan committed by mistake out of a task's branch.
const OUT_OF_DELIVERY: &str = "Keep the plan out of the delivery";

/// Whether the steps of a run's plan are judged at its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepJudging {
    /// The done steps are judged, and a failing one starts a fix run.
    Judge,
    /// The plan is kept but no step is judged: a per-item coordinator that holds no item has no item to check against.
    Skip,
}

impl Owner {
    /// Takes the plan of `task` out of its branch when its agent committed it, keeping the file in the worktree: the plan
    /// is the task's working file, never part of what it delivers. Only the roles whose branch is delivered (solo,
    /// coordinator, member) are looked at.
    ///
    /// What cannot be done is logged and does not stop the run's end: a plan left on the branch is the agent's mistake,
    /// not a reason to lose the run.
    pub(super) async fn keep_plan_out_of_delivery(&self, task: &TaskId, located: &Located) {
        match located.role {
            Role::Solo | Role::Coordinator | Role::Member => {}
            Role::Worker | Role::Reviewer | Role::Investigator | Role::Security => return,
        }
        match self.untrack_plan(task, located).await {
            Ok(Kept::Untracked(untracked)) => {
                log_decision("plan_out_of_delivery", &task.as_str(), &format!("{untracked:?}"));
            }
            Ok(Kept::OnTheBase) => log_decision(
                "plan_out_of_delivery",
                &task.as_str(),
                "left on the branch: the base branch tracks the plan",
            ),
            Err(error) => tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                task = %task,
                error = %error_chain(&error),
                "a plan committed by mistake cannot be taken out of the branch"
            ),
        }
    }

    /// Takes the plan of `task` out of git in its worktree. A worktree without the file is not asked: a plan the agent
    /// committed is in the worktree, and one it deleted since is not what its branch delivers as it is.
    async fn untrack_plan(&self, task: &TaskId, located: &Located) -> Result<Kept, OutOfDeliveryError> {
        let worktree = self.worktree_of(task, located)?;
        let file = worktree.as_path().join(PLAN_FILE);
        match tokio::fs::try_exists(&file).await {
            Ok(true) => {}
            Ok(false) => return Ok(Kept::Untracked(Untracked::NotTracked)),
            Err(source) => return Err(OutOfDeliveryError::Look { path: file, source }),
        }
        let plan = RepoPath::from_str(PLAN_FILE).map_err(OutOfDeliveryError::PlanPath)?;
        let agent = AgentName::from_str(&located.agent).map_err(|source| OutOfDeliveryError::Agent {
            name: located.agent.clone(),
            source,
        })?;
        let git = self.task_git_for(task, &worktree, &agent);
        let base = self.base_of(located)?;
        if git
            .tracks(&Revision::Branch(base), &plan)
            .await
            .map_err(OutOfDeliveryError::Git)?
        {
            // The repository keeps a plan of its own on its base: a change of it is the repository's, not the harness's.
            return Ok(Kept::OnTheBase);
        }
        git.untrack(&plan, OUT_OF_DELIVERY)
            .await
            .map(Kept::Untracked)
            .map_err(OutOfDeliveryError::Git)
    }

    /// The base branch of the repository of the team of `located`.
    fn base_of(&self, located: &Located) -> Result<BranchName, OutOfDeliveryError> {
        let team = self
            .parts
            .state
            .team(&located.team)
            .ok_or_else(|| OutOfDeliveryError::TeamGone {
                team: located.team.clone(),
            })?;
        self.parts
            .settings
            .config
            .repo(team.repo())
            .map(|repo| repo.base_branch.clone())
            .ok_or_else(|| OutOfDeliveryError::RepoGone {
                repo: team.repo().clone(),
            })
    }

    /// The worktree of `task`.
    fn worktree_of(&self, task: &TaskId, located: &Located) -> Result<AbsolutePath, OutOfDeliveryError> {
        let team = self
            .parts
            .state
            .team(&located.team)
            .ok_or_else(|| OutOfDeliveryError::TeamGone {
                team: located.team.clone(),
            })?;
        let path = self.parts.store.home().worktree_dir(team.repo(), task);
        match path.to_str() {
            Some(text) => AbsolutePath::from_str(text).map_err(|source| OutOfDeliveryError::Worktree {
                path: path.clone(),
                source: Some(source),
            }),
            None => Err(OutOfDeliveryError::Worktree { path, source: None }),
        }
    }
}

/// Whether the human's question about a task's plan was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanQuestion {
    /// The task's next questions file holds it, and the task's plan waits for its answer: the run's end is settled as
    /// a run that asked questions.
    Written,
    /// It could not be made or written (logged): the run's end is settled as the done it reported.
    NotWritten,
}

/// Whether the bus accepted the notice of unpublished work sent to a per-item coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeOutcome {
    /// The bus accepted the notice: the tip is stored and the event logged.
    Sent,
    /// The notice could not be built, rendered or sent (already logged): the tip stays unstored, so the next run end tries again.
    Failed,
}

/// Whether the end of a run was held back for its plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanHeld {
    /// The run ends as it reported.
    No,
    /// The run reported `DONE` and was sent back, or the human is asked: nobody is told it is done.
    Yes,
}

/// What the decision on the plan of a run reads besides the run's facts: the run's end, the plan read, the versions kept
/// before, and the first failed check of the run.
struct AtEnd<'a> {
    /// How the run ended.
    end: &'a RunEnd,
    /// What the end found of the plan.
    found: &'a Found,
    /// The versions of the plan kept from runs before this one.
    earlier: &'a [Plan],
    /// The first step of the run whose check failed, when the run judged one.
    mismatch: Option<PlanReason>,
}

/// What the end of a run found of the plan: what the decision reads, and the text as the task wrote it.
pub(super) struct Found {
    /// What the decision reads.
    read: PlanRead,
    /// The text of a plan that parses, as written; `None` otherwise.
    text: Option<String>,
}

/// Why existing step judgements in `history.db` could not be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PlanJudgementsError {
    /// Reading `history.db` failed.
    #[error("cannot read existing step judgements of task {task}")]
    Read {
        /// The task whose judgements were being read.
        task: TaskId,
        /// The underlying history reader failure.
        #[source]
        source: Box<ReadError>,
    },
    /// Joining the blocking history reader task failed.
    #[error("cannot join step judgements reader task for {task}")]
    Join {
        /// The task whose judgements were being read.
        task: TaskId,
        /// The underlying blocking task join failure.
        #[source]
        source: tokio::task::JoinError,
    },
}

/// Why a leftover or stopping command check could not be cleaned up.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PlanCheckCleanupError {
    /// The `tasks` directory cannot be read on startup.
    #[error("cannot read the tasks directory {}", path.display())]
    TasksDirRead {
        /// The tasks directory.
        path: PathBuf,
        /// The OS error.
        #[source]
        source: std::io::Error,
    },
    /// An entry of the `tasks` directory cannot be read on startup.
    #[error("cannot read an entry of the tasks directory {}", path.display())]
    TasksDirEntry {
        /// The tasks directory.
        path: PathBuf,
        /// The OS error.
        #[source]
        source: std::io::Error,
    },
    /// A running check record could not be recovered or its process group could not be ended.
    #[error("cannot end the running command check of task {task}")]
    Recover {
        /// The task.
        task: TaskId,
        /// The underlying recovery error.
        #[source]
        source: CheckError,
    },
    /// Joining the blocking recovery task failed.
    #[error("cannot join command check recovery task for {task}")]
    Join {
        /// The task.
        task: TaskId,
        /// The underlying blocking task join failure.
        #[source]
        source: tokio::task::JoinError,
    },
    /// Joining the blocking startup leftover recovery task failed.
    #[error("cannot join startup leftover command check recovery task for {}", path.display())]
    TasksDirJoin {
        /// The tasks directory.
        path: PathBuf,
        /// The underlying blocking task join failure.
        #[source]
        source: tokio::task::JoinError,
    },
}

/// Why the environment of a command check cannot be prepared.
#[derive(Debug, thiserror::Error)]
enum CheckEnvError {
    /// The agent's name in the state is not a valid [`AgentName`].
    #[error("invalid agent name {name:?}")]
    AgentName {
        /// The invalid name.
        name: String,
        /// What is wrong with it.
        #[source]
        source: InvalidName,
    },
    /// The directory of the daemon's `agent` binary cannot be resolved.
    #[error("cannot resolve the agent binary directory")]
    BinaryDir(#[from] crate::daemon::ExecutableError),
    /// The command check's environment variables cannot be built.
    #[error("cannot build the check environment")]
    Environment(#[from] agent_runtime::run::RunError),
}

/// The judgement of the steps of a plan at the end of a run: either all known now, or waiting for the command checks.
enum Judged {
    /// Every step is judged: the latest judgement of each step.
    Known(HashMap<ItemId, JudgementRecord>),
    /// The steps that run no command are judged (`inline_records`); the command checks of the others (`commands`, by
    /// step with the command) are ready to run in the background (`job`) and the run waits for them.
    Waiting {
        /// The judgements that were made without a command.
        inline_records: Vec<JudgementRecord>,
        /// The run whose end the judgements belong to.
        run: Option<RunId>,
        /// The steps whose commands run, in the order of the plan, with their commands.
        commands: Vec<(ItemId, String)>,
        /// The background job to spawn once `RunningPlanCheck` is durably saved.
        job: Box<PlanJob>,
    },
}

/// The decision on the plan of a run that waits for command checks: what the end of the run had to decide with.
pub(super) struct PlanWait {
    /// What the end of the run comes to without its plan.
    pub(super) settled: Settled,
    /// What the end found of the plan.
    pub(super) found: Found,
    /// The versions of the plan the history kept from runs before this one.
    pub(super) earlier: Vec<Plan>,
    /// The run whose end is judged.
    pub(super) run: Option<RunId>,
    /// The judgements made without a command, kept in memory so status snapshots keep them even without history.
    pub(super) inline_records: Vec<JudgementRecord>,
    /// The steps whose commands run in the background, in the order of the plan, with their commands.
    pub(super) commands: Vec<(ItemId, String)>,
}

/// What the plan of a finished run leaves to do: the end of the run is settled now, or it waits for command checks.
pub(super) enum PlanStep {
    /// The run's end is settled with this status and plan outcome.
    Done(Settled, PlanHeld),
    /// The run's end waits for its command checks, which are spawned after persisting `RunningPlanCheck`.
    Waiting(Box<PlanWait>, Box<PlanJob>),
}

/// A finished run whose end waits for its command checks, held by the owner until the checks end.
pub(super) struct Parked {
    /// The task's facts, as the run ended.
    pub(super) located: Located,
    /// The run that ended.
    pub(super) run: FinishedRun,
    /// What the end of the run waits to decide with.
    pub(super) wait: PlanWait,
    /// What aborts the background command check batch if the human stops or pauses the task.
    pub(super) abort: tokio::task::AbortHandle,
}

/// The text `tools/test-lock.sh` prints when the test lock is held; a check that prints this is not failed but
/// run again.
const LOCK_BUSY_MESSAGE: &str = "another tests are running now";

/// How long a check job waits before it runs a command again when the test lock is busy. The lock is held by
/// another test run of the machine, which takes minutes: a shorter wait only fills the log with refusals.
const LOCK_RETRY: Duration = Duration::from_secs(30);

/// How many runs a check refused by the busy test lock gets in all, the first included, before it is judged
/// failed: 20 runs [`LOCK_RETRY`] apart are 10 minutes, the stale bound of the test lock (`TEST_LOCK_STALE_MIN`).
const LOCK_RETRY_ATTEMPTS: u32 = 20;

/// The file name of the test lock's wait mark of a step check, in the directory of the check alone: the checkout's
/// temporary directory of a check that runs in a checkout, the task directory of any other.
const CHECK_LOCK_MARK_FILE: &str = "check-lock.mark";

/// The priority a step check gives itself in the machine's test-lock line: one of the values `tools/test-lock.sh`
/// takes in `TEST_LOCK_PRIORITY`, `member` for a check of a task (`merge` is for the merge gate).
const CHECK_LOCK_PRIORITY: &str = "member";

/// What a command check batch runs: the commands of one run, with what each needs, owned so that it runs in the
/// background. The batch runs them one after another and persists each judgement before starting the next command.
pub(super) struct CheckJob {
    /// The task whose steps are judged.
    task: TaskId,
    /// The task's team.
    team: TeamId,
    /// The task's worktree: where the commands run.
    worktree: PathBuf,
    /// The task's directory in the store: where the output and the record of the checks are kept.
    task_dir: PathBuf,
    /// The run whose end the checks judge.
    run: Option<RunId>,
    /// The time limit of each command, in seconds.
    check_seconds: u64,
    /// The prefixes of commands that are refused as checks.
    refuse: Vec<String>,
    /// The environment of each command.
    envs: Vec<(String, String)>,
    /// Inherited credential variables removed before each command starts.
    remove: Vec<agent_core::config::EnvName>,
    /// The steps to run, in the order of the plan, with their commands.
    commands: Vec<(Step, String)>,
    /// The history handle used to persist each command check's judgement as soon as it finishes.
    history: History,
    /// The clock used to stamp each command check's judgement.
    clock: SharedClock,
    /// How long to wait before retrying a check that was refused by the busy test lock.
    lock_retry: Duration,
    /// How long one uninterrupted wait of a command check in the test lock's line may last before the check is stopped
    /// and not judged; the wait is not a failed check.
    lock_wait_limit: Duration,
}

/// The results of a command check batch, one per command, in the order of the commands.
pub(super) struct CheckBatch {
    /// The judgement record of each command, or the clock error that prevented stamping a judgement.
    records: Result<Vec<JudgementRecord>, agent_core::state::InvalidTimestamp>,
}

/// The command checks of a run with the verification checkout of the commit they judge: they run in the checkout, and
/// the checkout is removed when they have ended.
pub(super) struct PlanJob {
    /// The commands to run, with what each needs.
    job: CheckJob,
    /// The checkout of the judged commit that the commands run in.
    checkout: JudgedCheckout,
}

impl PlanJob {
    /// Removes the checkout when a finished run cannot start its prepared checks.
    pub(super) async fn close(self) {
        self.checkout.close().await;
    }
}

/// Judges steps that read or execute against a prepared checkout. Returns inline judgements and the commands
/// that must run in the background. Nonexecuting steps are partitioned out before preparing this checkout.
async fn judge_steps_in(
    to_judge: Vec<&Step>,
    judged: &JudgedCheckout,
    context: &CheckContext<'_>,
    check_seconds: u64,
    refuse: &[String],
) -> (Vec<(ItemId, JudgementResult)>, Vec<(Step, String)>) {
    let mut inline = Vec::new();
    let mut commands = Vec::new();
    for step in to_judge {
        match check_run(step.check(), check_seconds, refuse) {
            CheckRun::Run(command) => commands.push((step.clone(), command.to_owned())),
            CheckRun::Inline | CheckRun::Refused | CheckRun::Disabled => {
                let result = match execute_verified_step_check(
                    context,
                    judged.checkout(),
                    judged.agent_binary_dir(),
                    step,
                )
                .await
                {
                    Ok(mut result) => {
                        if let Some(note) = judged.not_judged() {
                            attach_note(&mut result, note);
                        }
                        result
                    }
                    Err(error) => mismatch(
                        step.check().map(ToString::to_string),
                        format!("cannot run check: {}", error_chain(&error)),
                    ),
                };
                inline.push((step.id(), result));
            }
        }
    }
    (inline, commands)
}

/// Judges checks that do not read or execute against a commit, without requiring Git or a checkout.
async fn judge_without_checkout(steps: Vec<&Step>, context: &CheckContext<'_>) -> Vec<(ItemId, JudgementResult)> {
    let mut inline = Vec::new();
    for step in steps {
        let result = match execute_step_check(context, step).await {
            Ok(result) => result,
            Err(error) => mismatch(
                step.check().map(ToString::to_string),
                format!("cannot run check: {}", error_chain(&error)),
            ),
        };
        inline.push((step.id(), result));
    }
    inline
}

/// Converts a preparation failure into the user-facing judgement for every step that needed that checkout.
fn checkout_failures(steps: Vec<&Step>, error: &JudgedCheckoutError) -> Vec<(ItemId, JudgementResult)> {
    let reason = match error {
        JudgedCheckoutError::Checkout { .. } => error_chain(error),
        JudgedCheckoutError::NotUtf8 { .. }
        | JudgedCheckoutError::NotAbsolute { .. }
        | JudgedCheckoutError::Git { .. }
        | JudgedCheckoutError::DirectoryNamesExhausted { .. } => {
            format!(
                "cannot prepare the verification checkout of the commit: {}",
                error_chain(error)
            )
        }
    };
    steps
        .into_iter()
        .map(|step| {
            (
                step.id(),
                mismatch(step.check().map(ToString::to_string), reason.clone()),
            )
        })
        .collect()
}

/// Preserves each command's failure when its shared launch environment cannot be prepared.
fn environment_failures(commands: &[(Step, String)], error: &CheckEnvError) -> Vec<(ItemId, JudgementResult)> {
    let reason = error_chain(error);
    commands
        .iter()
        .map(|(step, command)| {
            (
                step.id(),
                mismatch(
                    Some(command.clone()),
                    format!("cannot prepare the environment of the check: {reason}"),
                ),
            )
        })
        .collect()
}

/// Whether the check of a step runs something or reads a file of the commit it judges, so that it needs a checkout:
/// a command that runs, or an `exists` check. The other checks are judged without one.
fn needs_checkout(check: Option<&Check>, run: &CheckRun<'_>) -> bool {
    matches!(check, Some(Check::Exists(_))) || matches!(run, CheckRun::Run(_))
}

/// Adds the note of a checkout's uncommitted paths to the reason of `result`, keeping any reason it has.
fn attach_note(result: &mut JudgementResult, note: &str) {
    result.reason = Some(match result.reason.take() {
        Some(reason) => format!("{reason}; {note}"),
        None => note.to_owned(),
    });
}

/// Runs one command check and judges it; a check that cannot run at all is a `Mismatch` with the reason. Without a
/// checkout the command runs in the worktree; with one, in the checkout of the judged commit, confined by its sandbox.
async fn run_check_once(
    context: &CheckContext<'_>,
    checkout: Option<&JudgedCheckout>,
    step: &Step,
    command: &str,
    lock_wait_limit: Duration,
) -> JudgementResult {
    let run = match checkout {
        Some(checkout) => {
            execute_verified_command_check(
                context,
                checkout.checkout(),
                checkout.agent_binary_dir(),
                step,
                command,
                lock_wait_limit,
            )
            .await
        }
        None => execute_command_check_with_lock_limit(context, step, command, lock_wait_limit).await,
    };
    match run {
        Ok(result) => result,
        Err(error) => mismatch(
            Some(command.to_owned()),
            format!("cannot run check: {}", error_chain(&error)),
        ),
    }
}

/// The environment of a step check's command: the environment of the job, and the variables that make
/// `tools/test-lock.sh` wait in line for the machine's test lock as a gate does, instead of refusing at once, and
/// name the file of its wait mark. A mark path that is not UTF-8 is not added: the command check then fails on its
/// running record, which lies in the same directory and must be a UTF-8 path too. The job's own values of these
/// variables are dropped: the command and the watcher must agree on one value, and a duplicate would not be read the
/// same way by both.
fn member_lock_envs(envs: &[(String, String)], mark: &Path) -> Vec<(String, String)> {
    let managed = [
        TEST_LOCK_WAIT_VARIABLE,
        TEST_LOCK_PRIORITY_VARIABLE,
        TEST_LOCK_MARK_VARIABLE,
    ];
    let mut with_lock: Vec<(String, String)> = envs
        .iter()
        .filter(|(name, _)| !managed.contains(&name.as_str()))
        .cloned()
        .collect();
    with_lock.push((TEST_LOCK_WAIT_VARIABLE.to_owned(), "1".to_owned()));
    with_lock.push((TEST_LOCK_PRIORITY_VARIABLE.to_owned(), CHECK_LOCK_PRIORITY.to_owned()));
    if let Some(text) = mark.to_str() {
        with_lock.push((TEST_LOCK_MARK_VARIABLE.to_owned(), text.to_owned()));
    }
    with_lock
}

/// The file the test lock's wait mark of the command checks of `job` is written to: a directory of its own, so that
/// no other check shares it.
fn lock_mark_path(job: &CheckJob, checkout: Option<&JudgedCheckout>) -> PathBuf {
    checkout
        .map_or(job.task_dir.as_path(), |checkout| {
            checkout.checkout().temporary().as_path()
        })
        .join(CHECK_LOCK_MARK_FILE)
}

/// Runs a command check, and again after [`CheckJob::lock_retry`] while the test lock refuses it, at most
/// [`LOCK_RETRY_ATTEMPTS`] runs in all. Any other result, a failure without the lock message included, is
/// returned at once; when the last run is refused too the result is a `Mismatch` that says so.
async fn run_check_until_the_lock_is_free(
    job: &CheckJob,
    context: &CheckContext<'_>,
    checkout: Option<&JudgedCheckout>,
    step: &Step,
    command: &str,
) -> JudgementResult {
    let mut judged = run_check_once(context, checkout, step, command, job.lock_wait_limit).await;
    for attempt in 1..=LOCK_RETRY_ATTEMPTS {
        if judged.state != JudgementState::Mismatch || !judged.tail.contains(LOCK_BUSY_MESSAGE) {
            return judged;
        }
        tracing::info!(
            event = LogEvent::PlanCheckLockBusy.as_str(),
            task = %job.task,
            step = %step.id(),
            attempt,
            retry_seconds = job.lock_retry.as_secs_f64(),
            "step check refused by the busy test lock",
        );
        if attempt == LOCK_RETRY_ATTEMPTS {
            judged.reason = Some("the test lock stayed busy for 10 minutes".to_owned());
            return judged;
        }
        tokio::time::sleep(job.lock_retry).await;
        judged = run_check_once(context, checkout, step, command, job.lock_wait_limit).await;
    }
    judged
}

/// Runs the commands of `job` in the checkout of the commit they judge, one after another, and removes the checkout when
/// they have ended. This is the batch the owner starts in the background.
async fn run_command_checks_in_checkout(job: PlanJob) -> CheckBatch {
    let PlanJob { job, checkout } = job;
    let batch = judge_commands(&job, Some(&checkout), checkout.not_judged()).await;
    checkout.close().await;
    batch
}

/// Runs the commands of `job` in its worktree, without a checkout or sandbox: the owner never does, and the tests of the
/// batch do so to judge a command on its own.
#[cfg(test)]
async fn run_command_checks(job: CheckJob) -> CheckBatch {
    judge_commands(&job, None, None).await
}

/// Runs the commands of `job` one after another, persisting each command's judgement before starting the next command,
/// and returns their records. With `checkout`, the commands run in it, and `not_judged` is the note of the worktree's
/// uncommitted paths that every judgement carries. Steps that name the same command are judged by one run of that
/// command; each step still gets its own record, log line and history row with its own step ID.
async fn judge_commands(job: &CheckJob, checkout: Option<&JudgedCheckout>, not_judged: Option<&str>) -> CheckBatch {
    let mut records = Vec::with_capacity(job.commands.len());
    let mark = lock_mark_path(job, checkout);
    let envs = member_lock_envs(&job.envs, &mark);

    // Group steps by command string, preserving the order of first appearance.
    let mut groups: Vec<(&str, Vec<&Step>)> = Vec::new();
    {
        let mut seen: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::with_capacity(job.commands.len());
        for (step, command) in &job.commands {
            if let Some(&idx) = seen.get(command.as_str()) {
                if let Some(group) = groups.get_mut(idx) {
                    group.1.push(step);
                }
            } else {
                seen.insert(command.as_str(), groups.len());
                groups.push((command.as_str(), vec![step]));
            }
        }
    }

    for (command, steps) in &groups {
        let Some(representative) = steps.first() else {
            // A group always has at least one step: every command comes from a step.
            continue;
        };
        let context = CheckContext {
            remove: &job.remove,
            worktree: checkout.map_or(job.worktree.as_path(), |checkout| {
                checkout.checkout().checkout().as_path()
            }),
            task_dir: &job.task_dir,
            run: job.run.as_ref(),
            check_seconds: job.check_seconds,
            check_refuse: &job.refuse,
            envs: &envs,
        };
        let mut judged = run_check_until_the_lock_is_free(job, &context, checkout, representative, command).await;
        if judged
            .reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with(LOCK_WAIT_NOT_JUDGED))
        {
            // The wait lasted at least the limit, which the stop comes after: the limit is the figure logged.
            tracing::warn!(
                event = LogEvent::PlanCheckNotJudged.as_str(),
                task = %job.task,
                step = %representative.id(),
                waited_seconds = job.lock_wait_limit.as_secs(),
                "step check waited in line for the test lock too long and was not judged",
            );
        }
        agent_runtime::plan::check::declare_build_timeout(&mut judged);
        if let Some(note) = not_judged {
            attach_note(&mut judged, note);
        }
        let at = match Timestamp::now(&job.clock) {
            Ok(at) => at,
            Err(error) => {
                return CheckBatch { records: Err(error) };
            }
        };
        for step in steps {
            let record = judged
                .clone()
                .into_record(job.task.clone(), job.team.clone(), job.run.clone(), at, step.id());
            log_decision(
                "plan_check",
                &format!("task={}, step={}", job.task, record.step),
                &format!(
                    "state={}, reason={:?}, output={:?}",
                    record.state.as_str(),
                    record.reason,
                    record.output_path
                ),
            );
            if job.history.is_writing()
                && let Err(error) = job.history.persist_judgements(vec![record.clone()]).await
            {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %job.task,
                    error = %error_chain(&error),
                    "plan judgements remain only in memory because history could not keep them"
                );
            }
            records.push(record);
        }
    }
    CheckBatch { records: Ok(records) }
}

/// The first step of `plan`, in its order, that is done and whose judgement in `judgements` is a mismatch of run `run`, as
/// the mismatch a run is sent back for: its check, the reason and the last lines of its output. A check whose output
/// cannot be read says so in its tail.
async fn first_mismatch(
    task_dir: &Path,
    plan: &Plan,
    judgements: &HashMap<ItemId, JudgementRecord>,
    run: Option<&RunId>,
) -> Option<PlanReason> {
    for step in plan.steps() {
        if step.state() != StepState::Done {
            continue;
        }
        let Some(record) = judgements
            .get(&step.id())
            .filter(|record| record.state == JudgementState::Mismatch && record.run.as_ref() == run)
        else {
            continue;
        };
        let tail = match &record.output_path {
            None => String::new(),
            Some(output) => match agent_runtime::plan::check::read_check_tail(&task_dir.join(output)).await {
                Ok(tail) => tail,
                Err(error) => format!("cannot read the check output {output}: {}", error_chain(&error)),
            },
        };
        return Some(PlanReason::Mismatch {
            step: step.id(),
            title: step.title().to_owned(),
            check: record.check.clone(),
            reason: record.reason.clone(),
            tail,
        });
    }
    None
}

/// The commands of the judgements that the gate refused, with their steps, in the order of `results`.
fn refused_gates(results: &[(ItemId, JudgementResult)]) -> Vec<(ItemId, String)> {
    results
        .iter()
        .filter(|(_, judged)| judged.gate_refused)
        .filter_map(|(step, judged)| judged.check_line.clone().map(|command| (*step, command)))
        .collect()
}

/// A judgement of a step that failed, with the check it failed on, if any, and why.
fn mismatch(check: Option<String>, reason: String) -> JudgementResult {
    JudgementResult {
        state: JudgementState::Mismatch,
        check_line: check,
        reason: Some(reason),
        duration_ms: 0,
        output_path: None,
        tail: String::new(),
        gate_refused: false,
    }
}

/// The steps of `plan` that still need a judgement for `run`.
fn steps_for_run<'a>(
    plan: &'a Plan,
    run: Option<&RunId>,
    earlier: (Option<&'a Plan>, &'a HashMap<RunId, Plan>),
    previous: &HashMap<ItemId, JudgementRecord>,
) -> Vec<&'a Step> {
    let (earlier_plan, earlier_by_run) = earlier;
    steps_to_judge_with(
        plan,
        |id| {
            let latest_step = earlier_plan.and_then(|plan| plan.step(id));
            if latest_step.is_none_or(|step| step.state() != StepState::Done) {
                return latest_step;
            }
            if let Some(judgement) = previous.get(id)
                && let Some(run_id) = &judgement.run
                && let Some(plan_at_run) = earlier_by_run.get(run_id)
            {
                return plan_at_run.step(id);
            }
            earlier_plan.and_then(|p| p.step(id))
        },
        |id| previous.get(id).map(|j| j.state),
    )
    .into_iter()
    .filter(|step| {
        !run.is_some_and(|current_run| {
            previous
                .get(&step.id())
                .is_some_and(|judgement| judgement.run.as_ref() == Some(current_run))
        })
    })
    .collect()
}

/// What the human's answer to the question about a task's plan says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanAnswer {
    /// Go on as it is: the plan is released, and the agent's next `DONE` is taken as it is.
    GoOn,
    /// Send the run back once more: one more send-back is granted and counted.
    OnceMore,
}

/// What [`Owner::apply_plan_answer`] did with the human's answer to a questions file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanApplied {
    /// The questions file was not the task's open plan question.
    Other,
    /// The human accepted going on as it is.
    GoOn {
        /// True when the asked run ended `DONE` and the task's role (`Solo` or `Member`) settles directly without
        /// starting another run.
        done: bool,
    },
    /// The human asked to send the task back once more.
    OnceMore,
}

impl Owner {
    /// Writes the question to the human about the plan of `task`, sent back as often as `[plan] bounces` allows and still
    /// against its plan for `reason`, as the task's next questions file, and records that its plan waits for the answer.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or has no questions number left.
    pub(super) async fn write_plan_question(
        &mut self,
        task: &TaskId,
        located: &Located,
        reason: &PlanReason,
    ) -> Result<PlanQuestion, OwnerError> {
        let (number, count) = {
            let found = self
                .parts
                .state
                .find_task(task)
                .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
            let number = next_number(found.member).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
            (number, found.member.plan().map_or(0, PlanKeeping::sent_back))
        };
        let now = Timestamp::now(&self.parts.clock)?;
        let path = self.parts.store.home().questions_file(task, number);
        if let Err(error) = self.put_plan_question(task, located, reason, count, number, now).await {
            // The human is not asked, and the run's end is the done it reported: losing the run would be worse.
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                path = %path.display(),
                error = %error_chain(&error),
                "the question about the plan cannot be written: the run counts as done"
            );
            return Ok(PlanQuestion::NotWritten);
        }
        self.member_mut(task)?.1.plan_asked(number);
        Ok(PlanQuestion::Written)
    }

    /// Renders the question about the plan of `task` and writes it to `task`'s questions file `number`.
    async fn put_plan_question(
        &self,
        task: &TaskId,
        located: &Located,
        reason: &PlanReason,
        count: u32,
        number: NonZeroU32,
        now: Timestamp,
    ) -> Result<(), PlanQuestionError> {
        let seeded = self
            .parts
            .state
            .find_task(task)
            .and_then(|found| found.member.plan())
            .map_or_else(Vec::new, |keeping| keeping.seeded_steps().to_vec());
        let lost = self
            .parts
            .state
            .find_task(task)
            .and_then(|found| found.member.plan())
            .map_or_else(Vec::new, |keeping| keeping.lost_titles().to_vec());
        let told = correction_for_task(&self.parts.texts, self.parts.store.home(), task, reason, &seeded, &lost)?;
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("agent", located.agent.as_str())?
            .with("count", count.to_string())?
            .with("reason", quote(&told))?;
        let text = self.parts.texts.render(HarnessPrompt::NoticePlanQuestion, &values)?;
        let path = self.parts.store.home().questions_file(task, number);
        if let Some(directory) = path.parent() {
            tokio::fs::create_dir_all(directory)
                .await
                .map_err(|source| PlanQuestionError::Directory {
                    path: directory.to_path_buf(),
                    source,
                })?;
        }
        super::question_files::set_aside_stray(self.parts.store.home(), task, number, &text).await?;
        replace_text_file(&path, &text, QUESTIONS_MODE).await?;
        super::question_files::keep_as_asked(self.parts.store.home(), task, number, &text, now, QUESTIONS_MODE).await?;
        Ok(())
    }

    /// Applies the human's answer `file` to questions `number` of `task` to its plan, when those are the questions about
    /// its plan; other questions change nothing of it. The task goes on with the answers either way.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone.
    pub(super) fn apply_plan_answer(
        &mut self,
        task: &TaskId,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Result<PlanApplied, OwnerError> {
        let done = {
            let found = self
                .parts
                .state
                .find_task(task)
                .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
            if found.member.plan().map(PlanKeeping::stage) != Some(PlanStage::Asked { question: number }) {
                return Ok(PlanApplied::Other);
            }
            let last_run_done = matches!(
                found.member.runs().last().map(agent_core::state::Run::state),
                Some(RunState::Ended {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done
                    },
                    ..
                })
            );
            last_run_done && matches!(found.role, Role::Solo | Role::Member)
        };
        let answer = plan_answer(file);
        let (_, mut member) = self.member_mut(task)?;
        let applied = match answer {
            PlanAnswer::GoOn => {
                member.release_plan();
                PlanApplied::GoOn { done }
            }
            PlanAnswer::OnceMore => {
                member.send_back_once_more();
                PlanApplied::OnceMore
            }
        };
        // The run before asked nothing: the next one is given the answers all the same.
        member.plan_answered(number);
        log_decision("plan_answer", &task.as_str(), &format!("{answer:?}"));
        Ok(applied)
    }
}

impl Owner {
    /// What the end `end` of a run of `task` does with its plan: what the worktree has is kept in the history, its
    /// command checks are started in the background, and a run that reported `DONE` against its plan is sent back or the
    /// human asked, by [`decide_plan_for_item`]. `settled` is what the run's end comes to otherwise. The decision is
    /// [`PlanStep::Waiting`] while command checks run: [`Owner::check_batch_done`] makes it when they have ended.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or has no questions number left.
    pub(super) async fn plan_step_at_end(
        &mut self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
        settled: Settled,
    ) -> Result<PlanStep, OwnerError> {
        // A per-item coordinator that holds no item skips plan step checks: it has no item to check against.
        // When its branch has commits ahead of the base, it is told on the bus and the event is logged.
        let itemless = self.parts.state.find_task(task).is_some_and(|found| {
            found.team.publication() == PublicationMode::PerItem
                && located.role == Role::Coordinator
                && assigned_item(found.team, found.member.agent()).is_none()
        });
        let judging = if itemless {
            self.tell_coordinator_of_unpublished_work(task).await;
            StepJudging::Skip
        } else {
            StepJudging::Judge
        };
        self.plan_step_for_regular_task(task, located, end, settled, judging)
            .await
    }

    /// Processes the plan step at end of run for every task: reads the plan from the worktree, keeps it, and decides
    /// whether to send the task back. `judging` says whether its done steps are judged (inline and command checks, a
    /// fix run on failure): [`StepJudging::Judge`] for every task, [`StepJudging::Skip`] for an itemless per-item
    /// coordinator, which keeps its plan but has no item to check its steps against.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or has no questions number left.
    async fn plan_step_for_regular_task(
        &mut self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
        settled: Settled,
        judging: StepJudging,
    ) -> Result<PlanStep, OwnerError> {
        let worktree = match self.worktree_of(task, located) {
            Ok(worktree) => worktree,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the plan of the task cannot be looked for"
                );
                return Ok(PlanStep::Done(settled, PlanHeld::No));
            }
        };
        let found = read_plan(&worktree.as_path().join(PLAN_FILE)).await;
        let run = self
            .parts
            .state
            .find_task(task)
            .and_then(|found| found.member.current_run().map(|run| run.id().clone()));
        let (earlier, earlier_by_run) = if matches!(found.read, PlanRead::Parsed(_)) {
            self.earlier_plans(task, run.as_ref()).await
        } else {
            (Vec::new(), HashMap::new())
        };
        let already_keeping_check = self
            .parts
            .state
            .find_task(task)
            .and_then(|found| found.member.plan_running_check())
            .is_some_and(|check| Some(&check.run) == run.as_ref());
        if !already_keeping_check {
            if let Some((_, mut member)) = self.parts.state.find_task_mut(task) {
                let delivered = member.take_plan_refused_gate();
                if !delivered.is_empty() {
                    tracing::debug!(
                        task = %task,
                        refused = delivered.len(),
                        "the run finished after being told of its refused gate checks"
                    );
                }
            }
            self.keep_plan(task, located, run.clone(), &found)?;
        }
        let mut failed = None;
        if let (StepJudging::Judge, PlanRead::Parsed(_)) = (judging, &found.read) {
            let judged = self
                .judge_steps_at_end(
                    task,
                    located,
                    run.as_ref(),
                    &found,
                    &worktree,
                    (earlier.last(), &earlier_by_run),
                )
                .await?;
            match judged {
                Judged::Known(latest) => {
                    if let PlanRead::Parsed(plan) = &found.read {
                        self.refresh_task_plan(task, plan, &latest);
                        let task_dir = self.parts.store.home().task_dir(task);
                        failed = first_mismatch(&task_dir, plan, &latest, run.as_ref()).await;
                    }
                }
                Judged::Waiting {
                    inline_records,
                    run,
                    commands,
                    job,
                } => {
                    return Ok(PlanStep::Waiting(
                        Box::new(PlanWait {
                            settled,
                            found,
                            earlier,
                            run,
                            inline_records,
                            commands,
                        }),
                        job,
                    ));
                }
            }
        } else {
            self.invalidate_task_plan(task);
        }
        let (settled, held) = self
            .decide_at_end(
                task,
                located,
                AtEnd {
                    end,
                    found: &found,
                    earlier: &earlier,
                    mismatch: failed,
                },
                settled,
            )
            .await?;
        Ok(PlanStep::Done(settled, held))
    }

    /// Tells a per-item coordinator that holds no item of its commits that reach no pull request. The notice is sent
    /// once per tip: when the coordinator was already told of this tip, nothing is sent or logged. The tip is stored and
    /// the event logged only after the bus accepted the notice, so a notice that failed is tried again at the next run end.
    async fn tell_coordinator_of_unpublished_work(&mut self, task: &TaskId) {
        // Extract the info we need from the state before mutable calls.
        let (repo, team_id, branch, items_text, agent_name) = match self.parts.state.find_task(task) {
            Some(found) => {
                let Ok(branch) = task_branch(&found.member.bus_agent().agent_name(), found.member.task()) else {
                    return;
                };
                let items_text = found
                    .team
                    .items()
                    .iter()
                    .filter_map(|progress| {
                        found
                            .team
                            .task_list()
                            .list()
                            .item(progress.id())
                            .map(|item| format!("- {} {}", item.id, item.title))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (
                    found.team.repo().clone(),
                    found.team.id().clone(),
                    branch,
                    items_text,
                    found.member.agent().agent_name(),
                )
            }
            None => return,
        };
        let Some((ahead, tip)) = self
            .check_coordinator_branch_ahead(&repo, &team_id, task, &branch, &agent_name)
            .await
        else {
            return;
        };
        let already_told = self
            .parts
            .state
            .find_task(task)
            .is_some_and(|found| found.member.coordinator_notified_tip() == Some(&tip));
        if already_told {
            return;
        }
        if self
            .send_coordinator_notice(task, &team_id, &agent_name, ahead, &items_text)
            .await
            == NoticeOutcome::Failed
        {
            return;
        }
        tracing::warn!(
            event = LogEvent::CoordinatorWorkUnpublished.as_str(),
            team = %team_id,
            task = %task,
            ahead = %ahead,
            "a per-item coordinator holds no item and has commits that reach no pull request"
        );
        if let Some((_, mut member)) = self.parts.state.find_task_mut(task) {
            member.set_coordinator_notified_tip(Some(tip));
        }
    }

    /// Sends the coordinator a bus notice of unpublished work on its branch. Returns whether the bus accepted it; a
    /// failure is logged here and nothing else is done.
    async fn send_coordinator_notice(
        &mut self,
        task: &TaskId,
        team_id: &TeamId,
        agent_name: &AgentName,
        ahead: u64,
        items_text: &str,
    ) -> NoticeOutcome {
        let values = match Variables::new()
            .with("task", task.as_str())
            .and_then(|v| v.with("team", team_id.as_str()))
            .and_then(|v| v.with("ahead", ahead.to_string()))
            .and_then(|v| v.with("items", items_text.to_owned()))
        {
            Ok(v) => v,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    team = %team_id,
                    task = %task,
                    error = %error_chain(&error),
                    "cannot build the notice of unpublished work of the coordinator"
                );
                return NoticeOutcome::Failed;
            }
        };
        let text = match self
            .parts
            .team_texts
            .render(TeamPrompt::CoordinatorWorkUnpublished, &values)
        {
            Ok(t) => t,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    team = %team_id,
                    task = %task,
                    error = %error_chain(&error),
                    "cannot render the notice of unpublished work of the coordinator"
                );
                return NoticeOutcome::Failed;
            }
        };
        let recipient = Recipient::Task {
            agent: agent_name.clone(),
            task: task.clone(),
        };
        match self.send_from_harness(&recipient, &Outgoing::Chat { text }).await {
            Ok(()) => NoticeOutcome::Sent,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    team = %team_id,
                    task = %task,
                    error = %error_chain(&error),
                    "cannot tell the coordinator of unpublished work"
                );
                NoticeOutcome::Failed
            }
        }
    }

    /// Returns `(ahead_count, tip)` when the coordinator's branch has commits ahead of the base; returns `None` when there
    /// are none or a git call failed (the failure is logged).
    async fn check_coordinator_branch_ahead(
        &mut self,
        repo: &RepoName,
        team_id: &TeamId,
        task: &TaskId,
        branch: &BranchName,
        agent_name: &AgentName,
    ) -> Option<(u64, CommitId)> {
        let base = match self.base_branch(repo) {
            Ok(base) => base,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::ConfigurationNameMissing.as_str(),
                    team = %team_id,
                    task = %task,
                    error = %error_chain(&error),
                    "the coordinator cannot be told of unpublished work"
                );
                return None;
            }
        };
        let git = match self.worktree_git(repo, task, agent_name) {
            Ok(git) => git,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team_id,
                    task = %task,
                    error = %error_chain(&error),
                    "the coordinator cannot be told of unpublished work"
                );
                return None;
            }
        };
        let branch_rev = Revision::Branch(branch.clone());
        let ahead = match git.commits_ahead(&Revision::Branch(base), &branch_rev).await {
            Ok(0) => return None,
            Ok(count) => count,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team_id,
                    task = %task,
                    error = %error_chain(&error),
                    "the coordinator cannot be told of unpublished work"
                );
                return None;
            }
        };
        let tip = match git.rev_parse(&branch_rev).await {
            Ok(rev) => match CommitId::from_str(rev.as_str()) {
                Ok(tip) => tip,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::GitCallFailed.as_str(),
                        team = %team_id,
                        task = %task,
                        error = %error_chain(&error),
                        "the coordinator cannot be told of unpublished work"
                    );
                    return None;
                }
            },
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team_id,
                    task = %task,
                    error = %error_chain(&error),
                    "the coordinator cannot be told of unpublished work"
                );
                return None;
            }
        };
        Some((ahead, tip))
    }

    /// What [`Owner::plan_step_at_end`] comes to for a caller that cannot wait for command checks: the status and the
    /// plan outcome, with the run held (`PlanHeld::Yes`) while its checks run.
    ///
    /// # Errors
    /// [`OwnerError`] as [`Owner::plan_step_at_end`].
    #[cfg(test)]
    pub(super) async fn plan_at_end(
        &mut self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
        settled: Settled,
    ) -> Result<(Settled, PlanHeld), OwnerError> {
        match self.plan_step_at_end(task, located, end, settled).await? {
            PlanStep::Done(settled, held) => Ok((settled, held)),
            PlanStep::Waiting(wait, job) => {
                job.close().await;
                Ok((wait.settled, PlanHeld::Yes))
            }
        }
    }

    /// The decision on the plan of a run of `task` that ended with `end`, once its judgements are known: a run that
    /// reported `DONE` against a plan that does not say so is sent back, and after the limit the human is asked.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or has no questions number left.
    async fn decide_at_end(
        &mut self,
        task: &TaskId,
        located: &Located,
        at: AtEnd<'_>,
        settled: Settled,
    ) -> Result<(Settled, PlanHeld), OwnerError> {
        let AtEnd {
            end,
            found,
            earlier,
            mismatch,
        } = at;
        let ends = self.parts.state.team(&located.team).map_or(DoneEnds::Work, |team| {
            done_ends_with(located.role, team.items().iter().map(ItemProgress::phase), |agent| {
                member_works(team, agent)
            })
        });
        if ends == DoneEnds::Turn {
            // The coordinator's members still work: its plan has steps for them, and the turn is not judged by it.
            log_decision("plan", &task.as_str(), &format!("{ends:?}"));
            return Ok((settled, PlanHeld::No));
        }
        let verdict = {
            let holder = self
                .parts
                .state
                .find_task(task)
                .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
            let member = holder.member;
            let known: Option<Vec<RequirementId>> = assigned_item(holder.team, member.agent()).map(|item| {
                item.requirements()
                    .into_iter()
                    .map(|requirement| requirement.id)
                    .collect()
            });
            let mismatch = if member.plan().is_some_and(PlanKeeping::judging) {
                mismatch
            } else {
                None
            };
            decide_plan_for_item(
                PlanFacts {
                    role: located.role,
                    end,
                    read: &found.read,
                    earlier,
                    keeping: member.plan(),
                    // The plan rules belong to the repository the item works on: its rules file holds its own ones.
                    policy: self.repo_config_of(holder.team.id()).plan(),
                },
                mismatch,
                known.as_deref(),
            )
        };
        log_decision("plan", &task.as_str(), &format!("{verdict:?}"));
        Ok(match verdict {
            PlanVerdict::Accept => {
                // Only a run that reports DONE settles the plan: the next send-back then starts a new count.
                if matches!(
                    end,
                    RunEnd::Reported {
                        outcome: RunOutcome::Done
                    }
                ) {
                    self.member_mut(task)?.1.accept_plan();
                }
                (settled, PlanHeld::No)
            }
            PlanVerdict::SendBack(reason) => {
                let (_, mut member) = self.member_mut(task)?;
                member.keep_lost_titles(lost_titles(earlier, &reason));
                member.send_back(reason);
                (Settled::Status(TaskStatus::Queued), PlanHeld::Yes)
            }
            PlanVerdict::AskHuman(reason) => {
                self.member_mut(task)?.1.keep_lost_titles(lost_titles(earlier, &reason));
                match self.write_plan_question(task, located, &reason).await? {
                    PlanQuestion::Written => (Settled::Questions, PlanHeld::Yes),
                    PlanQuestion::NotWritten => (settled, PlanHeld::No),
                }
            }
        })
    }

    /// The runs of `task` that worked for another item (or the next part of a split) than `run`: the plan of such a run
    /// belongs to an item that is closed, and a plan of `run` is not compared with it. None when `run` is none or not
    /// the task's.
    fn runs_of_another_item(&self, task: &TaskId, run: Option<&RunId>) -> HashSet<RunId> {
        let (Some(run), Some(found)) = (run, self.parts.state.find_task(task)) else {
            return HashSet::new();
        };
        let Some(current) = found.member.runs().iter().find(|candidate| candidate.id() == run) else {
            return HashSet::new();
        };
        let now = found.team.scopes_of(current.rounds());
        found
            .member
            .runs()
            .iter()
            .filter(|before| another_item(&found.team.scopes_of(before.rounds()), &now))
            .map(|before| before.id().clone())
            .collect()
    }

    /// The versions of the plan of `task` the history kept from runs other than `run`, oldest first, along with a map by
    /// run ID; none when the history cannot be read (logged): a step lost since then is then not found. A version of a
    /// run that worked for another item than `run` is left out of the first list: the plan belongs to the item; the map
    /// and the history keep it. A kept version that does not parse is left out and logged.
    pub(super) async fn earlier_plans(&self, task: &TaskId, run: Option<&RunId>) -> (Vec<Plan>, HashMap<RunId, Plan>) {
        let path = self.parts.store.home().history_file();
        let task_id = task.clone();
        let task_runs: Vec<RunId> = self
            .parts
            .state
            .find_task(task)
            .map(|found| found.member.runs().iter().map(|r| r.id().clone()).collect())
            .unwrap_or_default();
        let looked =
            tokio::task::spawn_blocking(move || Reader::open(&path).and_then(|reader| reader.plan_versions(&task_id)))
                .await;
        let records = match looked {
            Ok(Ok(records)) => records,
            Ok(Err(error)) => {
                // A home without a history (or one disabled) has kept no plan: nothing can be found lost.
                tracing::debug!(task = %task, error = %error_chain(&error), "no plan kept before can be read");
                return (Vec::new(), HashMap::new());
            }
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %task,
                    %error,
                    "the plans kept before cannot be read: no step is found lost"
                );
                return (Vec::new(), HashMap::new());
            }
        };
        let parsed: Vec<_> = records.iter().map(|record| (record, retained_plan(record))).collect();
        let closed = self.runs_of_another_item(task, run);
        // The history keeps a row only when it differs from the one before, so a plan read again by a run of the next
        // item is no row of its own: it counts as the plan of the item before, left over. That is also the plan of a
        // run that ended before it rewrote `.agent/plan.md`, the common case, which must not hold the next plan to it.
        let plans = parsed
            .iter()
            .filter(|(record, _)| record.run.as_ref() != run)
            .filter(|(record, _)| record.run.as_ref().is_none_or(|of| !closed.contains(of)))
            .filter_map(|(_, plan)| plan.clone())
            .collect();
        let by_run = expand_plans_by_run(&task_runs, &parsed);
        (plans, by_run)
    }

    /// Judges the steps of `found`'s plan that are to be judged at the end of `run`: the steps that run no command are
    /// judged now and recorded; the command checks of the others start in the background, and the run waits for them.
    ///
    /// A step whose check reads or runs anything (an `exists` check, a command) is judged in a verification checkout of
    /// the commit the worktree holds, never in the worktree itself; the uncommitted paths are named in the judgements.
    async fn judge_steps_at_end(
        &mut self,
        task: &TaskId,
        located: &Located,
        run: Option<&RunId>,
        found: &Found,
        worktree: &AbsolutePath,
        earlier: (Option<&Plan>, &HashMap<RunId, Plan>),
    ) -> Result<Judged, OwnerError> {
        let PlanRead::Parsed(plan) = &found.read else {
            return Ok(Judged::Known(HashMap::new()));
        };
        let previous = self.latest_judgements(task).await?;
        let to_judge = steps_for_run(plan, run, earlier, &previous);
        // The check rules belong to the repository the plan works for: its rules file holds its own ones.
        let config = self.repo_config_of(&located.team).plan();
        let check_seconds = config.check_seconds();
        let refuse = config.check_refuse().to_vec();
        let task_dir = self.parts.store.home().task_dir(task);
        let (with_checkout, without_checkout): (Vec<_>, Vec<_>) = to_judge
            .into_iter()
            .partition(|step| needs_checkout(step.check(), &check_run(step.check(), check_seconds, &refuse)));
        let context = CheckContext {
            remove: &[],
            worktree: &task_dir,
            task_dir: &task_dir,
            run,
            check_seconds: 0,
            check_refuse: &refuse,
            envs: &[],
        };
        let mut inline = judge_without_checkout(without_checkout, &context).await;
        if with_checkout.is_empty() {
            self.note_refused_gates(task, &inline)?;
            return self.known_judgements(task, located, run, inline).await;
        }
        let judged = match self.prepare_judged_checkout(task, worktree).await {
            Ok(judged) => judged,
            Err(error) => {
                inline.extend(checkout_failures(with_checkout, &error));
                self.note_refused_gates(task, &inline)?;
                return self.known_judgements(task, located, run, inline).await;
            }
        };
        let context = CheckContext {
            remove: &[],
            worktree: judged.checkout().checkout().as_path(),
            ..context
        };
        let (checked_inline, commands) = judge_steps_in(with_checkout, &judged, &context, check_seconds, &refuse).await;
        inline.extend(checked_inline);
        if let Err(error) = self.note_refused_gates(task, &inline) {
            judged.close().await;
            return Err(error);
        }
        if commands.is_empty() {
            judged.close().await;
            return self.known_judgements(task, located, run, inline).await;
        }
        let environment = match self.check_environment(task, located).await {
            Ok(envs) => envs,
            Err(error) => {
                judged.close().await;
                inline.extend(environment_failures(&commands, &error));
                return self.known_judgements(task, located, run, inline).await;
            }
        };
        let inline_records = match self.persist_inline(task, located, run, inline).await {
            Ok(records) => records,
            Err(error) => {
                judged.close().await;
                return Err(error);
            }
        };
        let ids = commands
            .iter()
            .map(|(step, command)| (step.id(), command.clone()))
            .collect();
        let job = Box::new(PlanJob {
            job: CheckJob {
                task: task.clone(),
                team: located.team.clone(),
                worktree: worktree.as_path().to_path_buf(),
                task_dir,
                run: run.cloned(),
                check_seconds,
                refuse,
                envs: environment
                    .env
                    .into_iter()
                    .map(|(name, value)| (name.as_str().to_owned(), value))
                    .collect(),
                remove: environment.remove,
                commands,
                history: self.history.clone(),
                clock: self.parts.clock.clone(),
                lock_retry: LOCK_RETRY,
                lock_wait_limit: self.check_lock_wait_limit,
            },
            checkout: judged,
        });
        Ok(Judged::Waiting {
            inline_records,
            run: run.cloned(),
            commands: ids,
            job,
        })
    }

    /// Records the judgements of the steps that were judged without a command, and returns their records; none is
    /// recorded when there are none.
    async fn persist_inline(
        &mut self,
        task: &TaskId,
        located: &Located,
        run: Option<&RunId>,
        inline: Vec<(ItemId, JudgementResult)>,
    ) -> Result<Vec<JudgementRecord>, OwnerError> {
        if inline.is_empty() {
            return Ok(Vec::new());
        }
        let records = self.records_of(task, located, run, inline)?;
        drop(self.record_judgements(task, records.clone()).await?);
        Ok(records)
    }

    /// The verification checkout of the commit `worktree` holds now, for the checks of `task`, under the daemon's
    /// policy: the sandbox decided here, before any check of the commit starts.
    ///
    /// # Errors
    /// [`JudgedCheckoutError`] when the worktree cannot be read or its checkout cannot be prepared.
    async fn prepare_judged_checkout(
        &self,
        task: &TaskId,
        worktree: &AbsolutePath,
    ) -> Result<JudgedCheckout, JudgedCheckoutError> {
        let settings = CheckoutSettings::new(
            *self.parts.settings.config.verify(),
            &self.test_lock_file,
            self.parts.store.home().absolute_root(),
        )?;
        let git = self.task_git_with_identity(task, worktree, check_checkout::verification_identity());
        check_checkout::judge_worktree_with_git(
            &settings,
            task,
            worktree,
            &git,
            self.parts.store.home(),
            self.parts.engine.agent_binary_dir(),
        )
        .await
    }

    /// The environment command checks of the task of `located` run with: what a run of its agent gets from the daemon.
    ///
    /// # Errors
    /// [`CheckEnvError`] when the agent's name, the daemon's executable, the `PATH` or the home cannot be resolved.
    async fn check_environment(
        &self,
        task: &TaskId,
        located: &Located,
    ) -> Result<agent_runtime::run::AgentEnvironment, CheckEnvError> {
        let agent: AgentName = located.agent.parse().map_err(|source| CheckEnvError::AgentName {
            name: located.agent.clone(),
            source,
        })?;
        let identity = CommitIdentity::for_agent(self.parts.settings.config.git(), &agent);
        let binary_dir = crate::daemon::resolve_agent_binary_dir()?;
        let mut envs = agent_runtime::run::check_environment_with_access(
            &self.parts.settings.secrets,
            &binary_dir,
            &self.parts.settings.config.binaries().agent_path,
            agent_runtime::run::EnvironmentLocation {
                home: self.parts.store.home().root(),
                task_dir: &self.parts.store.home().task_dir(task),
                access: self.parts.settings.config.github().agent_access,
            },
            &identity,
        )
        .await?;
        let incremental = if self.parts.settings.config.build().incremental {
            "1"
        } else {
            "0"
        };
        let name = "CARGO_INCREMENTAL"
            .parse()
            .map_err(|source| agent_runtime::run::RunError::EnvName {
                name: "CARGO_INCREMENTAL",
                source,
            })?;
        envs.env.insert(name, incremental.to_owned());
        Ok(envs)
    }

    /// Starts the command checks of a run in the background: the owner goes on while they run, and their batch is
    /// taken by [`Owner::check_batch_done`] when it ends.
    pub(super) fn start_command_checks(&mut self, task: &TaskId, job: PlanJob) -> tokio::task::AbortHandle {
        // The job runs on a task of its own: without the owner's subscriber its log records (the refusals of the busy test
        // lock among them) would reach no history.
        let abort = self
            .checks
            .spawn(run_command_checks_in_checkout(job).with_current_subscriber());
        self.checking.insert(abort.id(), task.clone());
        abort
    }

    /// Ends any recorded command check process group of `task` on the blocking thread pool so `/proc` scanning never
    /// blocks the async owner loop.
    async fn recover_task_checks(&self, task: &TaskId) -> Result<Option<NonZeroU32>, PlanCheckCleanupError> {
        let task_dir = self.parts.store.home().task_dir(task);
        let task_id = task.clone();
        let joined = tokio::task::spawn_blocking(move || recover_checks(&task_dir))
            .await
            .map_err(|source| PlanCheckCleanupError::Join {
                task: task_id.clone(),
                source,
            })?;
        joined.map_err(|source| PlanCheckCleanupError::Recover { task: task_id, source })
    }

    /// Ends the parked command check of `task` when the human stops or pauses the task, and settles the run with the
    /// requested halt.
    ///
    /// # Errors
    /// [`OwnerError`] when the check process group cannot be ended or the state cannot be saved.
    pub(super) async fn halt_parked_check(&mut self, task: &TaskId) -> Result<(), OwnerError> {
        let Some(parked) = self.parked.remove(task) else {
            return Ok(());
        };
        self.checking.remove(&parked.abort.id());
        self.aborted_checks.insert(parked.abort.id());
        parked.abort.abort();
        self.recover_task_checks(task).await?;
        let now = Timestamp::now(&self.parts.clock)?;
        let mut events = Vec::new();
        let stop_cause = self.stop_causes.get(task).copied();
        self.end_run(
            task,
            &parked.located.team,
            now,
            RunEnd::Stopped,
            false,
            parked.run.final_message.as_deref(),
            &mut events,
        )?;
        if let Some((_, mut member)) = self.parts.state.find_task_mut(task) {
            member.set_plan_running_check(None);
        }
        let status = self
            .halts
            .remove(task)
            .map_or(TaskStatus::Stopped, crate::daemon::control::halted_status);
        if status == TaskStatus::Stopped {
            self.move_idle(
                task,
                &parked.located.team,
                status,
                agent_core::state::IdleCause::Stopped(stop_cause.unwrap_or(agent_core::state::StopCause::Human)),
                &mut events,
            )?;
        } else {
            self.move_to(task, &parked.located.team, status, &mut events)?;
        }
        self.hangs.remove(task);
        self.wakes.remove(task);
        self.commit(task, &parked.located, now, events, None).await?;
        self.release_run_worktree_targets(task);
        self.after_run(
            task,
            &parked.located,
            &RunEnd::Stopped,
            parked.run.final_message.as_deref(),
        )
    }

    /// Takes the command checks of a run that ended: their results are recorded, and the run is ended with its plan's
    /// decision, as if no check had waited.
    ///
    /// # Errors
    /// [`OwnerError`] when the batch belongs to no task that waits, or the run cannot be ended.
    pub(super) async fn check_batch_done(
        &mut self,
        joined: Result<(tokio::task::Id, CheckBatch), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (id, outcome) = match joined {
            Ok((id, batch)) => (id, Ok(batch)),
            Err(error) => (error.id(), Err(error)),
        };
        let Some(task) = self.checking.remove(&id) else {
            if self.aborted_checks.remove(&id) || outcome.as_ref().is_err_and(tokio::task::JoinError::is_cancelled) {
                return Ok(());
            }
            return Err(OwnerError::UnknownCheck { id });
        };
        self.aborted_checks.remove(&id);
        let parked = self
            .parked
            .remove(&task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let PlanWait {
            settled,
            found,
            earlier,
            run,
            inline_records,
            commands,
        } = parked.wait;
        let mut latest = self.latest_judgements(&task).await?;
        for record in inline_records {
            latest.insert(record.step, record);
        }
        match outcome {
            Ok(batch) => {
                for record in batch.records? {
                    latest.insert(record.step, record);
                }
            }
            Err(error) => {
                // The batch ended without its results: every command of it is a mismatch, with the reason.
                let mut failed = Vec::with_capacity(commands.len());
                for (step, command) in &commands {
                    let reason = format!("the check did not finish: {}", error_chain(&error));
                    failed.push((*step, mismatch(Some(command.clone()), reason)));
                }
                let records = self.records_of(&task, &parked.located, run.as_ref(), failed)?;
                for (step, record) in self.record_judgements(&task, records).await? {
                    latest.insert(step, record);
                }
            }
        }
        let mut mismatch = None;
        if let PlanRead::Parsed(plan) = &found.read {
            self.refresh_task_plan(&task, plan, &latest);
            let task_dir = self.parts.store.home().task_dir(&task);
            mismatch = first_mismatch(&task_dir, plan, &latest, run.as_ref()).await;
        }
        let (settled, held) = self
            .decide_at_end(
                &task,
                &parked.located,
                AtEnd {
                    end: &parked.run.classified.end,
                    found: &found,
                    earlier: &earlier,
                    mismatch,
                },
                settled,
            )
            .await?;
        let result = self.finish(&task, parked.located, parked.run, settled, held).await;
        self.release_run_worktree_targets(&task);
        result
    }

    /// The judgements of a run that waits for no command, recorded.
    async fn known_judgements(
        &mut self,
        task: &TaskId,
        located: &Located,
        run: Option<&RunId>,
        inline: Vec<(ItemId, JudgementResult)>,
    ) -> Result<Judged, OwnerError> {
        let records = self.records_of(task, located, run, inline)?;
        Ok(Judged::Known(self.record_judgements(task, records).await?))
    }

    /// Keeps the commands of the judgements that the gate refused in the plan keeping of `task`, for the next run to be
    /// told once.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone.
    fn note_refused_gates(&mut self, task: &TaskId, results: &[(ItemId, JudgementResult)]) -> Result<(), OwnerError> {
        let (_, mut member) = self.member_mut(task)?;
        for (step, command) in refused_gates(results) {
            member.add_plan_refused_gate(step, command);
        }
        Ok(())
    }

    /// The judgement records of `results` of a run of `task`, stamped now.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock cannot give the time.
    fn records_of(
        &self,
        task: &TaskId,
        located: &Located,
        run: Option<&RunId>,
        results: Vec<(ItemId, JudgementResult)>,
    ) -> Result<Vec<JudgementRecord>, OwnerError> {
        let at = Timestamp::now(&self.parts.clock)?;
        Ok(results
            .into_iter()
            .map(|(step, result)| result.into_record(task.clone(), located.team.clone(), run.cloned(), at, step))
            .collect())
    }

    /// Keeps `records` in the history and returns the latest judgement of every step of `task`, as known now.
    pub(super) async fn record_judgements(
        &mut self,
        task: &TaskId,
        records: Vec<JudgementRecord>,
    ) -> Result<HashMap<ItemId, JudgementRecord>, OwnerError> {
        let mut latest = self.latest_judgements(task).await?;
        for record in &records {
            log_decision(
                "plan_check",
                &format!("task={task}, step={}", record.step),
                &format!(
                    "state={}, reason={:?}, output={:?}",
                    record.state.as_str(),
                    record.reason,
                    record.output_path
                ),
            );
            latest.insert(record.step, record.clone());
        }
        if !records.is_empty() && self.history.is_writing() {
            match self.history.persist_judgements(records).await {
                Ok(()) => {}
                Err(error) => {
                    // History degradation keeps the task running; the cached judgement is not durable.
                    tracing::warn!(
                        event = LogEvent::HistoryRecordIncomplete.as_str(),
                        task = %task,
                        error = %error_chain(&error),
                        "plan judgements remain only in memory because history could not keep them"
                    );
                }
            }
        }
        Ok(latest)
    }

    /// Ends the command checks still running when the daemon stops: each is aborted, and the process group it started is
    /// ended from its record, so that no check outlives the daemon.
    ///
    /// # Errors
    /// [`OwnerError`] when a recorded command check process group cannot be ended.
    pub(super) async fn stop_checks(&mut self) -> Result<(), OwnerError> {
        self.checks.abort_all();
        while let Some(joined) = self.checks.join_next_with_id().await {
            if let Err(error) = joined
                && !error.is_cancelled()
            {
                tracing::error!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    error = %error_chain(&error),
                    "a command check ended with an error when the daemon stopped"
                );
            }
        }
        let mut first_error: Option<PlanCheckCleanupError> = None;
        let draining: Vec<TaskId> = self.checking.drain().map(|(_id, task)| task).collect();
        for task in draining {
            if let Err(error) = self.recover_task_checks(&task).await {
                tracing::error!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the process of a command check could not be ended when the daemon stopped"
                );
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        self.aborted_checks.clear();
        self.parked.clear();
        if let Some(error) = first_error {
            return Err(error.into());
        }
        Ok(())
    }

    /// Ends the command checks that a daemon which died left running, from their records, on the blocking thread pool
    /// before any run is looked at so directory traversal and `/proc` scanning never block the async executor.
    ///
    /// # Errors
    /// [`OwnerError`] when the tasks directory cannot be read or a recorded check cannot be ended.
    pub(super) async fn recover_leftover_checks(&self) -> Result<(), OwnerError> {
        let tasks_dir = self.parts.store.home().tasks_dir();
        let dir_for_join = tasks_dir.clone();
        let joined = tokio::task::spawn_blocking(move || end_leftover_checks_in(&tasks_dir))
            .await
            .map_err(|source| PlanCheckCleanupError::TasksDirJoin {
                path: dir_for_join,
                source,
            })?;
        joined.map_err(Into::into)
    }

    /// Synchronous leftover-check helper for direct unit tests; production startup recovery calls
    /// [`Self::recover_leftover_checks`] on the blocking thread pool.
    #[cfg(test)]
    pub(super) fn end_leftover_checks(&self) -> Result<(), OwnerError> {
        end_leftover_checks_in(&self.parts.store.home().tasks_dir()).map_err(Into::into)
    }

    /// Finishes the runs that had ended before a restart and were waiting for their plan command checks or settlement.
    ///
    /// # Errors
    /// [`OwnerError`] when a recovered run cannot be finished or the state cannot be saved.
    pub(super) async fn recover_plan_checks(&mut self) -> Result<(), OwnerError> {
        let pending: Vec<(TaskId, agent_core::state::RunningPlanCheck)> = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                let crew = team.crew().roster().into_iter().map(|(_, member)| member);
                crew.chain(team.reviewers().iter()).filter_map(|member| {
                    member
                        .plan_running_check()
                        .cloned()
                        .map(|check| (member.task().clone(), check))
                })
            })
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        for (task, check) in pending {
            let has_current = self
                .parts
                .state
                .find_task(&task)
                .and_then(|found| found.member.current_run())
                .is_some_and(|run| run.id() == &check.run);
            if !has_current {
                if let Some((_, mut member)) = self.parts.state.find_task_mut(&task) {
                    member.set_plan_running_check(None);
                }
                self.save().await?;
                continue;
            }
            let progress = if check.made_progress {
                agent_runtime::run::Progress::Made
            } else {
                agent_runtime::run::Progress::Nothing
            };
            let run = FinishedRun {
                classified: agent_core::decide::outcome::Classified {
                    end: check.end,
                    pause: check.pause,
                },
                finish: agent_core::decide::outcome::RunFinish {
                    exit: agent_core::decide::outcome::ExitStatus::Code(0),
                    stopped_by: agent_core::decide::outcome::StoppedBy::Nobody,
                },
                progress,
                used_tool: true,
                session: None,
                final_message: check.final_message,
            };
            self.finished(&task, run).await?;
        }
        Ok(())
    }

    /// The latest judgements of steps of `task` kept in history, keyed by step ID.
    ///
    /// # Errors
    /// [`OwnerError::PlanJudgementsRead`] when an existing `history.db` cannot be read.
    pub(super) async fn latest_judgements(
        &self,
        task: &TaskId,
    ) -> Result<HashMap<ItemId, JudgementRecord>, OwnerError> {
        let path = self.parts.store.home().history_file();
        if !path.exists() {
            return Ok(HashMap::new());
        }
        let task_id = task.clone();
        let looked = tokio::task::spawn_blocking(move || {
            Reader::open(&path).and_then(|reader| reader.latest_judgements(&task_id))
        })
        .await;
        match looked {
            Ok(Ok(map)) => Ok(map),
            Ok(Err(ReadError::Empty { .. })) => Ok(HashMap::new()),
            Ok(Err(source)) => {
                let error = PlanJudgementsError::Read {
                    task: task.clone(),
                    source: Box::new(source),
                };
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %task,
                    reason = %error_chain(&error),
                    "the previous judgements could not be read"
                );
                Err(OwnerError::PlanJudgementsRead(error))
            }
            Err(source) => {
                let error = PlanJudgementsError::Join {
                    task: task.clone(),
                    source,
                };
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %task,
                    reason = %error_chain(&error),
                    "the previous judgements could not be read"
                );
                Err(OwnerError::PlanJudgementsRead(error))
            }
        }
    }

    /// Hands what was found of the plan of `task` at the end of `run` to the history.
    fn keep_plan(&self, task: &TaskId, located: &Located, run: Option<RunId>, found: &Found) -> Result<(), OwnerError> {
        let at = Timestamp::now(&self.parts.clock)?;
        let read = match (&found.read, &found.text) {
            (PlanRead::Parsed(_), Some(text)) => HistoryPlanRead::Version { text: text.clone() },
            (PlanRead::Parsed(plan), None) => HistoryPlanRead::Version { text: plan.to_text() },
            (PlanRead::Missing, _) => HistoryPlanRead::Missing,
            (PlanRead::Unreadable { line, detail }, _) => HistoryPlanRead::Unreadable {
                line: *line,
                detail: detail.clone(),
            },
        };
        self.history.write_plans(vec![PlanRecord {
            task: task.clone(),
            team: located.team.clone(),
            run,
            at,
            read,
        }]);
        Ok(())
    }

    /// Reads and parses the plan file in the worktree of `task` for snapshot recovery.
    async fn read_worktree_plan(&self, task: &TaskId) -> Option<Plan> {
        let located = match self.locate(task) {
            Ok(located) => located,
            Err(error) => {
                tracing::warn!(task = %task, error = %error_chain(&error), "cannot locate task for plan snapshot");
                return None;
            }
        };
        let worktree = match self.worktree_of(task, &located) {
            Ok(worktree) => worktree,
            Err(error) => {
                tracing::warn!(task = %task, error = %error_chain(&error), "cannot locate worktree for plan snapshot");
                return None;
            }
        };
        let plan_file = worktree.as_path().join(PLAN_FILE);
        let text = match read_text_file(&plan_file, MAX_TASK_LIST_BYTES).await {
            Ok(Some(file)) => file.text,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(
                    task = %task,
                    path = %plan_file.display(),
                    error = %error_chain(&error),
                    "cannot read plan file for snapshot"
                );
                return None;
            }
        };
        match parse_plan(&text) {
            Ok(plan) => Some(plan),
            Err(error) => {
                tracing::warn!(
                    task = %task,
                    error = %error_chain(&error),
                    "cannot parse plan file for snapshot"
                );
                None
            }
        }
    }

    /// Asynchronously populates the in-memory plan summaries of all existing tasks at daemon recovery.
    pub(super) async fn load_plan_snapshots(&mut self) {
        let history_path = self.parts.store.home().history_file();
        let is_writing = self.history.is_writing();
        let mut parsed_tasks = Vec::new();
        for team in self.parts.state.teams() {
            let mut tasks = Vec::new();
            for (_role, member) in team.crew().roster() {
                tasks.push(member.task().clone());
            }
            for reviewer in team.reviewers() {
                tasks.push(reviewer.task().clone());
            }
            for task in tasks {
                if let Some(plan) = self.read_worktree_plan(&task).await {
                    parsed_tasks.push((task, plan));
                }
            }
        }

        let mut loaded = HashMap::new();
        for (task, plan) in parsed_tasks {
            let has_done = plan.steps().any(|s| s.state() == StepState::Done);

            let (judgements, earlier_by_run) = if has_done && is_writing {
                let path = history_path.clone();
                let task_id = task.clone();
                let task_runs: Vec<RunId> = self
                    .parts
                    .state
                    .find_task(&task)
                    .map(|found| found.member.runs().iter().map(|r| r.id().clone()).collect())
                    .unwrap_or_default();
                let looked = tokio::task::spawn_blocking(move || {
                    let reader = Reader::open(&path)?;
                    let latest = reader.latest_judgements(&task_id)?;
                    let records = reader.plan_versions(&task_id)?;
                    let parsed: Vec<_> = records.iter().map(|record| (record, retained_plan(record))).collect();
                    let by_run = expand_plans_by_run(&task_runs, &parsed);
                    Ok::<_, ReadError>((latest, by_run))
                })
                .await;

                match looked {
                    Ok(Ok(pair)) => pair,
                    Ok(Err(error)) => {
                        tracing::warn!(
                            event = LogEvent::HistoryRecordIncomplete.as_str(),
                            task = %task,
                            error = %error_chain(&error),
                            "latest plan judgements could not be read for snapshot"
                        );
                        (HashMap::new(), HashMap::new())
                    }
                    Err(join_err) => {
                        tracing::warn!(
                            event = LogEvent::HistoryRecordIncomplete.as_str(),
                            task = %task,
                            error = %join_err,
                            "failed to join task reading judgements for snapshot"
                        );
                        (HashMap::new(), HashMap::new())
                    }
                }
            } else {
                (HashMap::new(), HashMap::new())
            };

            let summaries: Vec<PlanStepSummary> = plan
                .steps()
                .map(|step| step_summary(step, &judgements, &earlier_by_run))
                .collect();
            loaded.insert(task, summaries);
        }

        self.task_plans = loaded;
    }

    /// Stores the parsed `plan` and latest `judgements` of `task` in cache for status snapshots.
    pub(super) fn refresh_task_plan(
        &mut self,
        task: &TaskId,
        plan: &Plan,
        judgements: &HashMap<ItemId, JudgementRecord>,
    ) {
        let summaries: Vec<PlanStepSummary> = plan
            .steps()
            .map(|step| {
                let is_done = step.state() == StepState::Done;
                let judgement = if is_done { judgements.get(&step.id()) } else { None };
                PlanStepSummary {
                    id: step.id(),
                    mark: step.state(),
                    title: step.title().to_owned(),
                    state: judgement.map(|j| j.state),
                    reason: judgement.and_then(|j| j.reason.clone()),
                }
            })
            .collect();
        self.task_plans.insert(task.clone(), summaries);
    }

    /// Removes `task`'s plan summaries from the status snapshot cache.
    pub(super) fn invalidate_task_plan(&mut self, task: &TaskId) {
        self.task_plans.remove(task);
    }
}

/// Builds a [`PlanStepSummary`] for a step from the recovered plan and latest judgements.
fn step_summary(
    step: &agent_core::plan::Step,
    judgements: &HashMap<ItemId, JudgementRecord>,
    earlier_by_run: &HashMap<RunId, Plan>,
) -> PlanStepSummary {
    let is_done = step.state() == StepState::Done;
    let (state, reason) = if is_done {
        match judgements.get(&step.id()) {
            Some(j) => {
                let step_at_run = j
                    .run
                    .as_ref()
                    .and_then(|r| earlier_by_run.get(r))
                    .and_then(|p| p.step(&step.id()));
                if step_at_run == Some(step) {
                    (Some(j.state), j.reason.clone())
                } else {
                    (None, None)
                }
            }
            None => (None, None),
        }
    } else {
        (None, None)
    };
    PlanStepSummary {
        id: step.id(),
        mark: step.state(),
        title: step.title().to_owned(),
        state,
        reason,
    }
}

/// Parses a retained plan, logging why an invalid version cannot supply a snapshot.
fn retained_plan(record: &PlanRecord) -> Option<Plan> {
    match &record.read {
        HistoryPlanRead::Missing | HistoryPlanRead::Unreadable { .. } => None,
        HistoryPlanRead::Version { text } => match parse_plan(text) {
            Ok(plan) => Some(plan),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %record.task,
                    error = %error_chain(&error),
                    "cannot parse retained plan for snapshot"
                );
                None
            }
        },
    }
}

/// Expands deduplicated plan versions across chronological runs, carrying forward the active plan.
fn expand_plans_by_run(task_runs: &[RunId], records: &[(&PlanRecord, Option<Plan>)]) -> HashMap<RunId, Plan> {
    let mut by_run = HashMap::new();
    let mut active_plan: Option<Plan> = None;
    let mut record_iter = records.iter().peekable();

    for run_id in task_runs {
        while let Some((record, plan)) = record_iter.peek() {
            match &record.run {
                None => active_plan.clone_from(plan),
                Some(r) if r == run_id => active_plan.clone_from(plan),
                Some(_) => break,
            }
            record_iter.next();
        }
        if let Some(plan) = &active_plan {
            by_run.insert(run_id.clone(), plan.clone());
        }
    }
    for (record, plan) in records {
        if let (Some(run_id), Some(plan)) = (&record.run, plan) {
            by_run.entry(run_id.clone()).or_insert_with(|| plan.clone());
        }
    }
    by_run
}

/// Whether the member `agent` of `team` still works on its item: it does unless it waits after a run that ended
/// `DONE`, which hands the item to the coordinator. A name the crew does not have works, which keeps the turn open.
fn member_works(team: &Team, agent: &AgentName) -> bool {
    let Some((_, member)) = team
        .crew()
        .roster()
        .into_iter()
        .find(|(_, member)| member.agent().name() == agent.as_str())
    else {
        return true;
    };
    let finished = member.status() == TaskStatus::Waiting
        && member.runs().last().is_some_and(|run| {
            matches!(
                run.state(),
                RunState::Ended {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done
                    },
                    ..
                }
            )
        });
    !finished
}

/// What the file `path` of a plan holds: missing, unreadable with why, or the plan with its text.
async fn read_plan(path: &Path) -> Found {
    let read = match read_text_file(path, MAX_TASK_LIST_BYTES).await {
        Ok(None) => PlanRead::Missing,
        Ok(Some(file)) => match parse_plan(&file.text) {
            Ok(plan) => {
                return Found {
                    read: PlanRead::Parsed(plan),
                    text: Some(file.text),
                };
            }
            Err(error) => PlanRead::unreadable_in(&error, &file.text),
        },
        Err(TextFileError::TooLarge { limit }) => PlanRead::unreadable(&PlanError::TooLarge {
            len: limit.saturating_add(1),
            max: limit,
        }),
        Err(error) => PlanRead::Unreadable {
            line: None,
            detail: error_chain(&error),
        },
    };
    Found { read, text: None }
}

/// What the human's answer `file` to the question about a plan says: the recommendation (`ok`) or an answer that names
/// option `a` (including after a leading `ok`, such as `ok — a)`) is "go on as it is"; any other answer, the human's
/// own words too, sends the run back once more, so that the agent reads it with the answers.
fn plan_answer(file: &QuestionsFile) -> PlanAnswer {
    match file.entries().first().and_then(Entry::verdict) {
        Some(Verdict::Accept) => PlanAnswer::GoOn,
        Some(Verdict::Own(text)) if names_option_a(without_ok(text.as_str())) => PlanAnswer::GoOn,
        Some(Verdict::Own(_)) | None => PlanAnswer::OnceMore,
    }
}

/// Drops a leading `ok` (in any case, when not followed by an alphanumeric character) and any following non-letter
/// characters after trimming leading whitespace; otherwise returns `text` unchanged.
fn without_ok(text: &str) -> &str {
    let mut chars = text.trim_start().chars();
    if matches!((chars.next(), chars.next()), (Some('o' | 'O'), Some('k' | 'K'))) {
        let rest = chars.as_str();
        if rest.chars().next().is_none_or(|next| !next.is_alphanumeric()) {
            return rest.trim_start_matches(|ch: char| !ch.is_alphabetic());
        }
    }
    text
}

/// The permission bits of a questions file the harness writes: the human's to read and edit.
const QUESTIONS_MODE: u32 = 0o600;

/// Why the question about a plan cannot be written.
#[derive(Debug, thiserror::Error)]
enum PlanQuestionError {
    /// The texts do not take their values.
    #[error("the question cannot be made")]
    Compose(#[from] ComposeError),
    /// A variable of the question is not valid.
    #[error("a variable of the question is not valid")]
    Variable(#[from] VariablesError),
    /// The question cannot be rendered.
    #[error("the question cannot be rendered")]
    Render(#[from] RenderTextError),
    /// The directory of the task's files cannot be made.
    #[error("cannot make the directory {path:?}")]
    Directory {
        /// The directory.
        path: PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
    /// A stray questions file cannot be moved aside before writing the plan question.
    #[error("the existing questions file cannot be set aside")]
    SetAside(#[from] super::question_files::SetAsideError),
    /// The file cannot be written.
    #[error("the questions file cannot be written")]
    Write(#[from] ReplaceError),
}

/// The correction a run sent back for `reason` is told: a text of the catalog for each reason.
///
/// # Errors
/// [`ComposeError`] when the text does not take its values: a mistake of the prompt files, which the daemon checks
/// when it starts.
#[cfg(test)]
fn correction(texts: &HarnessPrompts, reason: &PlanReason) -> Result<String, ComposeError> {
    render_correction(texts, None, reason, &[])
}

/// The correction a run of `task` in `home` sent back for `reason` is told, resolving task-specific paths such as the
/// unreadable questions file.
///
/// # Errors
/// [`ComposeError`] when the text does not take its values: a mistake of the prompt files, which the daemon checks
/// when it starts.
pub(super) fn correction_for_task(
    texts: &HarnessPrompts,
    home: &Home,
    task: &TaskId,
    reason: &PlanReason,
    seeded: &[SeededStep],
    lost: &[LostTitle],
) -> Result<String, ComposeError> {
    render_correction_with(texts, Some((home, task)), reason, seeded, lost)
}

/// Renders the correction prompt for a dropped seeded worker step, appending the seeded title when known.
fn render_worker_step_dropped(
    texts: &HarnessPrompts,
    step: ItemId,
    seeded: &[SeededStep],
) -> Result<String, ComposeError> {
    let mut text = texts.render(
        HarnessPrompt::PlanWorkerStepDropped,
        &Variables::new().with("step", step.to_string())?,
    )?;
    if let Some(entry) = seeded.iter().find(|entry| entry.id == step) {
        let title = texts.render(
            HarnessPrompt::PlanWorkerStepTitle,
            &Variables::new()
                .with("step", step.to_string())?
                .with("title", entry.title.as_str())?,
        )?;
        text.push('\n');
        text.push_str(&title);
    }
    Ok(text)
}

/// Renders the correction prompt for `reason`, using `target` to format task-relative paths when available; a lost step
/// is told without its title.
#[cfg(test)]
fn render_correction(
    texts: &HarnessPrompts,
    target: Option<(&Home, &TaskId)>,
    reason: &PlanReason,
    seeded: &[SeededStep],
) -> Result<String, ComposeError> {
    render_correction_with(texts, target, reason, seeded, &[])
}

/// Like `render_correction`, telling each step that `reason` finds lost with its title in `lost`, when `lost` has it.
fn render_correction_with(
    texts: &HarnessPrompts,
    target: Option<(&Home, &TaskId)>,
    reason: &PlanReason,
    seeded: &[SeededStep],
    lost: &[LostTitle],
) -> Result<String, ComposeError> {
    let mut text = render_reason(texts, target, reason, seeded)?;
    let titles: Vec<String> = reason
        .lost_steps()
        .iter()
        .filter_map(|id| lost.iter().find(|title| title.id == *id))
        .map(|title| format!("- {} {}", title.id, title.title))
        .collect();
    if !titles.is_empty() {
        let told = texts.render(
            HarnessPrompt::PlanLostStepTitles,
            &Variables::new().with("titles", titles.join("\n"))?,
        )?;
        text.push('\n');
        text.push_str(&told);
    }
    Ok(text)
}

/// The text of the correction for `reason` alone, as `render_correction_with` tells it.
fn render_reason(
    texts: &HarnessPrompts,
    target: Option<(&Home, &TaskId)>,
    reason: &PlanReason,
    seeded: &[SeededStep],
) -> Result<String, ComposeError> {
    let steps =
        |steps: &[agent_core::ids::ItemId]| steps.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
    let text = match reason {
        PlanReason::WorkerStepDropped(step) => render_worker_step_dropped(texts, *step, seeded)?,
        PlanReason::Missing => texts.render(HarnessPrompt::PlanMissing, &Variables::new())?,
        PlanReason::Unreadable { detail, .. } => texts.render(
            HarnessPrompt::PlanUnreadable,
            &Variables::new().with("error", detail.as_str())?,
        )?,
        PlanReason::Unfinished { steps: ids } => texts.render(
            HarnessPrompt::PlanUnfinished,
            &Variables::new().with("steps", steps(ids))?,
        )?,
        PlanReason::LostStep { steps: ids } => texts.render(
            HarnessPrompt::PlanLostStep,
            &Variables::new().with("steps", steps(ids))?,
        )?,
        PlanReason::NoRequirement {
            without,
            unknown,
            known,
        } => {
            let listed = |names: Vec<String>| {
                if names.is_empty() {
                    "none".to_owned()
                } else {
                    names.join(", ")
                }
            };
            texts.render(
                HarnessPrompt::PlanNoRequirement,
                &Variables::new()
                    .with("without", listed(without.iter().map(ToString::to_string).collect()))?
                    .with("unknown", listed(unknown.iter().map(ToString::to_string).collect()))?
                    .with("known", listed(known.iter().map(ToString::to_string).collect()))?,
            )?
        }
        PlanReason::Mismatch {
            step,
            title,
            check,
            reason,
            tail,
        } => texts.render(
            HarnessPrompt::PlanMismatch,
            &Variables::new()
                .with("step", step.to_string())?
                .with("title", title.as_str())?
                .with("check", check.as_deref().unwrap_or(""))?
                .with("reason", reason.as_deref().unwrap_or(""))?
                .with("output", tail.as_str())?,
        )?,
        PlanReason::FaultAndMismatch { fault, mismatch } => {
            let fault_text = match fault {
                PlanFault::Unfinished { steps: ids } => texts.render(
                    HarnessPrompt::PlanUnfinished,
                    &Variables::new().with("steps", steps(ids))?,
                )?,
                PlanFault::LostStep { steps: ids } => texts.render(
                    HarnessPrompt::PlanLostStep,
                    &Variables::new().with("steps", steps(ids))?,
                )?,
            };
            let mismatch_text = texts.render(
                HarnessPrompt::PlanMismatch,
                &Variables::new()
                    .with("step", mismatch.step.to_string())?
                    .with("title", mismatch.title.as_str())?
                    .with("check", mismatch.check.as_deref().unwrap_or(""))?
                    .with("reason", mismatch.reason.as_deref().unwrap_or(""))?
                    .with("output", mismatch.tail.as_str())?,
            )?;
            format!("{fault_text}\n\n{mismatch_text}")
        }
        PlanReason::QuestionsUnreadable { number, detail } => {
            let file = target.map_or_else(
                || format!("questions-{number}.md"),
                |(home, task)| home.run_questions_file(task, *number).display().to_string(),
            );
            texts.render(
                HarnessPrompt::QuestionsUnreadable,
                &Variables::new().with("file", file)?.with("error", detail.as_str())?,
            )?
        }
    };
    Ok(text)
}

/// Logs at `warn` that the entry `path` of the tasks directory is skipped because it is not a task; `reason` says why.
/// It is not an error: the other scans of `tasks/` skip such entries too, and a stray entry must not stop the daemon at
/// start.
fn skip_task_entry(path: &Path, reason: &str) {
    // No `event` field: a new event name would change the catalog of log events. A warning without one goes to the
    // daemon's stderr, which is where a skipped entry is wanted.
    tracing::warn!(
        path = %path.display(),
        reason,
        "an entry of the tasks directory that is not a task is skipped"
    );
}

/// Scans `tasks_dir` on a blocking thread and ends any command check process groups left running by a dead daemon.
fn end_leftover_checks_in(tasks_dir: &Path) -> Result<(), PlanCheckCleanupError> {
    let entries = match std::fs::read_dir(tasks_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            let error = PlanCheckCleanupError::TasksDirRead {
                path: tasks_dir.to_path_buf(),
                source,
            };
            tracing::error!(
                event = LogEvent::DaemonTaskFailed.as_str(),
                error = %error_chain(&error),
                "cannot read the tasks directory to end leftover command checks"
            );
            return Err(error);
        }
    };
    let mut first_error: Option<PlanCheckCleanupError> = None;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(source) => {
                let error = PlanCheckCleanupError::TasksDirEntry {
                    path: tasks_dir.to_path_buf(),
                    source,
                };
                tracing::error!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    error = %error_chain(&error),
                    "cannot read an entry of the tasks directory for leftover command checks"
                );
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
        };
        let path = entry.path();
        let Ok(name) = entry.file_name().into_string() else {
            skip_task_entry(&path, "its name is not valid UTF-8");
            continue;
        };
        let Ok(task) = TaskId::from_str(&name) else {
            skip_task_entry(&path, "its name is not a task ID");
            continue;
        };
        if let Err(source) = recover_checks(&tasks_dir.join(task.as_str())) {
            let error = PlanCheckCleanupError::Recover {
                task: task.clone(),
                source,
            };
            tracing::error!(
                event = LogEvent::DaemonTaskFailed.as_str(),
                task = %task,
                error = %error_chain(&error),
                "a command check left by a dead daemon could not be ended"
            );
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests;
