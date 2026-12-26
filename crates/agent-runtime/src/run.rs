//! The run engine: everything one run of a model CLI needs, from its files to its classified end.
//!
//! [`RunEngine::run`] builds the run through the CLI's adapter, lays down the files the adapter asks for, starts the
//! CLI under the supervisor and follows its output: every line goes to the adapter's parser and its events to the
//! task's activity log, and a run with no activity for the watchdog's limit is killed. When the process is over, the
//! final message, the error tail and the exit status are classified (`agent_core::decide::outcome`). The engine
//! touches no state: what the end means for the task is the daemon's decision.

pub mod activity;
mod call_steps;
mod cli_settings;
pub mod compose;
pub mod context;
mod hold;
mod launch;
pub mod outcome;
mod readings;
mod refusals;
mod second_look;
pub mod serena;
pub use launch::{AgentEnvironment, EnvironmentLocation, check_environment, check_environment_with_access};
mod output;
mod profile;
pub use profile::SandboxProfile;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::cli::codex::rollout::{codex_home, codex_home_of_env, rollout_readings};
use agent_core::cli::{
    ActivityEvent, BuildRunError, McpServerKind, OutputError, OutputParser, RunMode, RunOutput, RunUsage, SessionId,
};
use agent_core::config::{
    AbsolutePath, CliArgs, CommandLine, Config, EnvName, InvalidValue, ModelName, Secrets, Watchdog,
};
use agent_core::decide::loop_failures::{Due, LoopFailures};
use agent_core::decide::outcome::{
    Classified, ClassifyError, ExitStatus, LimitContext, RunFinish, StoppedBy, classify_outcome,
};
use agent_core::history::{Launch, Record, RunChanges, StepKind};
use agent_core::ids::{AgentName, BranchName, RunId, TaskId};
use agent_core::kinds::CliKind;
use agent_core::limit_reading::LimitReading;
use agent_core::prompt::VariablesError;
use agent_core::sandbox::TeammatePlaces;
use agent_core::serena::{RemindAfter, SessionTally};
use agent_core::state::{CommitId, InvalidTimestamp, Timestamp};
use serde_json::json;
use time::UtcOffset;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use crate::clock::SharedClock;
use crate::git::{CommitIdentity, GitError, Revision};
use crate::harness_prompts::{HarnessPrompts, RenderTextError};
use crate::history::{CaptureKind, History, RunExitRecord, RunUsageRecord, log_decision};
use crate::process::{ExitReport, ProcessError, RunningProcess, Supervisor, error_chain};
use crate::run::output::{OutputTail, read_end};
pub use crate::run::serena::DueReminder;
use crate::run::serena::{SessionWatch, Watched as WatchStep};

use crate::store::{Home, StateStore, StoreError};
pub use hold::{HoldGuard, WatchdogHold};
pub use launch::{agent_path_directories, keep_out_of_git, keep_out_of_git_with_git};
pub use readings::RunReadings;

/// One best-effort history boundary may spend fifteen seconds collecting Git data, plus bounded child cleanup.
/// Under a load average of 30 to 47 a `git add` of a large worktree takes more than two seconds: a record kept late
/// is worth more than a record lost, and the run only waits this long when Git is slow.
const HISTORY_CAPTURE_BUDGET: Duration = Duration::from_secs(15);

/// How long a prompt may be to travel as one argument of a command line; longer ones go through a file. Linux refuses
/// an argument over 128 KiB, and a CLI adds its own flags around it.
pub const MAX_PROMPT_ARGUMENT_BYTES: usize = 100_000;

/// How often a run's output is looked at, unless the timings say otherwise.
const DEFAULT_POLL: Duration = Duration::from_secs(1);

/// How long a stopped run has to end by itself, unless the timings say otherwise.
const DEFAULT_STOP_GRACE: Duration = Duration::from_secs(10);

/// The shortest time between two looks: a zero would make the engine spin.
const MIN_POLL: Duration = Duration::from_millis(1);

/// How often the engine looks at a run's output, and how long it waits for a stopped one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunTimings {
    /// The time between two looks at the output of a run: for new lines and for the watchdog.
    pub poll: Duration,
    /// The silence after which a run is hung.
    pub hang: Duration,
    /// How long a stopped run has to end after `SIGTERM` before `SIGKILL`.
    pub stop_grace: Duration,
}

impl RunTimings {
    /// The timings of the configuration: its hang limit, a look every second and a grace of ten seconds.
    #[must_use]
    pub fn from_config(watchdog: &Watchdog) -> Self {
        Self {
            poll: DEFAULT_POLL,
            hang: watchdog.hang_minutes.as_duration(),
            stop_grace: DEFAULT_STOP_GRACE,
        }
    }
}

/// What a [`RunEngine`] is made of.
#[derive(Debug, Clone)]
pub struct EngineParts {
    /// The store, for the activity logs and the layout of the home.
    pub store: Arc<StateStore>,
    /// The texts of the harness, for the prompt file.
    pub texts: Arc<HarnessPrompts>,
    /// The configuration: the programs, the `PATH` of the agents and the limits.
    pub config: Arc<Config>,
    /// The secrets: the environment of every run.
    pub secrets: Arc<Secrets>,
    /// The runs the engine may have going at once.
    pub supervisor: Supervisor,
    /// The clock that stamps the activity and the end of a run.
    pub clock: SharedClock,
    /// The machine's offset from UTC, with which a reset time without a zone is read.
    pub local_offset: UtcOffset,
    /// How often and how long.
    pub timings: RunTimings,
    /// The directory of the agent/daemon executable, prepended to `PATH` for agent runs.
    pub agent_binary_dir: AbsolutePath,
}

/// Where the readings of a Codex run are: its session file in the Codex home, and the day the file is looked for from.
struct RolloutLookup {
    /// The Codex home of the run, in which `sessions/` holds the rollout files.
    codex_home: PathBuf,
    /// The session of the run; its file name ends with the session's ID.
    session: SessionId,
    /// The local day the search starts from: the day the run ends, when its readings are read. Codex files a session under
    /// its start day, and the search goes back seven days from this one.
    today: time::Date,
}

/// Reads the readings of the session file `lookup` names, off the async thread. A read that fails is logged inside
/// [`rollout_readings`] or here, and the run keeps no readings for it: the run is not an error.
async fn read_rollout(job: &RunJob, lookup: RolloutLookup) -> Vec<LimitReading> {
    let RolloutLookup {
        codex_home,
        session,
        today,
    } = lookup;
    match tokio::task::spawn_blocking(move || rollout_readings(&codex_home, &session, today)).await {
        Ok(readings) => readings,
        Err(error) => {
            tracing::warn!(
                event = agent_core::log::LogEvent::CliOutputUnreadable.as_str(),
                task = %job.task,
                run = %job.run,
                error = %error,
                "the Codex session file is not read: its limit readings are not shown"
            );
            Vec::new()
        }
    }
}

/// Extra context for computing a task's Landlock sandbox rules (`sandbox-rules.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxRunContext {
    /// The agent (or investigator, or pool worker) running the task.
    pub agent: AgentName,
    /// Other tasks' directories and worktrees granted read-only in `full` mode (teammates, or a pool worker's
    /// requester).
    pub teammate_places: Vec<TeammatePlaces>,
    /// The repository's main checkout outside its git directory, if any (never granted readable or writable).
    pub repo_checkout: Option<AbsolutePath>,
    /// The base branch of the task's repository, whose `origin/<base>` the daemon fetches before a sandboxed start.
    /// `None` when the caller does not know the repository: the sandboxed start then fetches no base branch. The
    /// daemon never reads `state.json` for the base: that happens only when no `SandboxRunContext` is passed at all.
    pub base_branch: Option<BranchName>,
}

/// One run to carry out.
#[derive(Debug, Clone)]
pub struct RunJob {
    /// Filesystem profile selected from the run's investigation metadata.
    pub sandbox_profile: SandboxProfile,
    /// The task the run belongs to.
    pub task: TaskId,
    /// The run's ID: the name of its directory.
    pub run: RunId,
    /// The model CLI.
    pub cli: CliKind,
    /// The model, or the CLI's default.
    pub model: Option<ModelName>,
    /// The agent's extra arguments for the CLI.
    pub extra_args: CliArgs,
    /// A new session, or the one to resume.
    pub mode: RunMode,
    /// The whole prompt.
    pub prompt: String,
    /// The agent's worktree: where the CLI runs.
    pub working_dir: AbsolutePath,
    /// Whose the commits the agent makes in the run are: the agent's, never the human's.
    pub identity: CommitIdentity,
    /// The MCP servers the run gets, each with its whole command line.
    pub mcp_servers: BTreeMap<McpServerKind, CommandLine>,
    /// The model's context window in tokens, the agent's `context`; `None` leaves the CLI what it knows.
    pub context: Option<u64>,
    /// The most tokens the model writes in one answer, the agent's `output`; `None` leaves the CLI its own fallback.
    pub output: Option<u64>,
}

/// A run that went to its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedRun {
    /// How it ended, and the pause that implies.
    pub classified: Classified,
    /// How the process ended and who ended it.
    pub finish: RunFinish,
    /// The session the CLI named last: the one a later run resumes.
    pub session: Option<SessionId>,
    /// The agent's final message.
    pub final_message: Option<String>,
    /// Whether the run did anything but start.
    pub progress: Progress,
    /// Whether the run recorded a step that calls a tool: a bus call, a tool call, a command or a change of a file.
    /// A `STATUS: FAILED` run that called no tool is started once in a new session before its task fails.
    pub used_tool: bool,
}

/// Whether a run did anything but start: what tells a run that hangs after some work from one that hangs at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// It started, and printed nothing more than information or errors.
    Nothing,
    /// It made a step, an edit or a message.
    Made,
}

/// What became of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunVerdict {
    /// The process ended, by itself or stopped by the watchdog.
    Finished(Box<FinishedRun>),
    /// The engine was told to stop (the daemon shuts down): the process was stopped and nothing is classified.
    Interrupted {
        /// The session the CLI had named by then.
        session: Option<SessionId>,
    },
}

/// Why a run could not be carried out.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// A program has a malformed or unsupported ELF interpreter header.
    #[error("cannot discover reader interpreter for {path:?}")]
    ReaderInterpreter {
        /// Canonical executable being inspected.
        path: PathBuf,
        /// Bounded ELF parsing failure.
        source: agent_core::sandbox::ElfInterpreterError,
    },
    /// A canonical executable lies in a place the reader can modify.
    #[error("reader program {program:?} is inside writable place {place:?}")]
    ReaderWritableProgram {
        /// Executable after resolving symbolic links.
        program: PathBuf,
        /// Canonical writable grant containing it.
        place: PathBuf,
    },
    /// A writable grant overlaps the reader's worktree or git storage.
    #[error("reader writable place {place:?} overlaps read-only place {path:?}")]
    ReaderWritableProtected {
        /// Canonical worktree or git storage that must remain read-only.
        path: PathBuf,
        /// Canonical writable grant overlapping it.
        place: PathBuf,
    },
    /// A requested readable root would reopen a closed program folder.
    #[error("reader place {path:?} is inside closed program folder {closed:?}")]
    ReaderClosedPlace {
        /// Requested root after resolving symbolic links.
        path: PathBuf,
        /// Program folder that must stay closed.
        closed: PathBuf,
    },
    /// Read-only run access has no separate credential.
    #[error(transparent)]
    GithubAccess(#[from] agent_core::config::GithubAccessError),
    /// The daemon could not copy or restore executable CLI settings.
    #[error("cannot copy or restore CLI settings at {path:?}")]
    CliSettings {
        /// Protected copy whose operation failed.
        path: PathBuf,
        /// Filesystem or worker failure, retained for diagnostics.
        source: std::io::Error,
    },
    /// A sandboxed child changed settings that can execute commands in later CLI sessions.
    #[error("cli_settings_changed: {files:?}")]
    CliSettingsChanged {
        /// Original settings roots repaired after the child exited.
        files: Vec<PathBuf>,
    },
    /// A daemon Git boundary refusal occurred for the task's worktree.
    #[error("{}", .0.failure_reason())]
    GitBoundary(crate::git::task::TaskGitRefusal),
    /// A run credential could not be issued.
    #[error("cannot issue control credentials for {task}")]
    Credential {
        /// The task whose run could not start.
        task: TaskId,
        /// The credential lifecycle failure.
        source: crate::control_tokens::TokenError,
    },
    /// Creating or configuring the run's cgroup directory failed before spawn.
    #[error("cannot create cgroup for {task}")]
    CgroupCreate {
        /// The task whose run cgroup could not be created.
        task: TaskId,
        /// The cgroup setup failure.
        source: crate::cgroup::CreateRunError,
    },
    /// The blocking task that creates the run's cgroup failed to join.
    #[error("cgroup creation task failed for {task}")]
    CgroupCreateTask {
        /// The task whose run cgroup creation task failed.
        task: TaskId,
        /// The tokio join failure.
        source: tokio::task::JoinError,
    },
    /// The adapter cannot build the run.
    #[error("cannot build the run of {task}")]
    Build {
        /// The task.
        task: TaskId,
        /// What the adapter refused.
        source: BuildRunError,
    },
    /// The agent runs with an account that `agents.toml` no longer has.
    #[error("the account {account} is not in the configuration")]
    UnknownAccount {
        /// The account.
        account: agent_core::config::AccountName,
    },
    /// A sandboxed run would write its CLI's default directory, because its account does not set the variable that
    /// moves the CLI's state out of it. The run is refused before its CLI starts.
    #[error(
        "the sandboxed agent {agent} would write the CLI's default directory {path:?}: set {variable} in [accounts.{account}.env] and log in there once"
    )]
    SandboxCliVariableMissing {
        /// The agent that would start, for the message.
        agent: String,
        /// The account whose environment lacks the variable (a placeholder when the run has no account).
        account: String,
        /// The variable that the account must set, as the CLI reads it.
        variable: &'static str,
        /// The default directory the CLI would write without the variable.
        path: PathBuf,
    },
    /// A sandboxed run would write a directory the CLI uses by default, because its account points a variable that
    /// moves the CLI's state at it, directly or through a symbolic link. The run is refused before its CLI starts.
    #[error(
        "the sandboxed agent {agent} would write the CLI's own directory {path:?}: {variable} in [accounts.{account}.env] must name a directory of its own, not one the CLI uses by default"
    )]
    SandboxCliVariableOverlaps {
        /// The agent that would start, for the message.
        agent: String,
        /// The account whose environment sets the variable (a placeholder when the run has no account).
        account: String,
        /// The variable whose directory overlaps.
        variable: &'static str,
        /// The directory the variable grants, as written in the account.
        path: PathBuf,
    },
    /// A directory a sandboxed run grants cannot be resolved through its symbolic links, so the run cannot be checked
    /// against the CLI's own directories. The run is refused before its CLI starts.
    #[error("cannot resolve the directory {path:?} of the sandbox through its symbolic links")]
    SandboxPathUnresolved {
        /// The path as the account or the CLI names it.
        path: PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
    /// A path is not UTF-8 text, which the adapters need.
    #[error("the path {path:?} is not UTF-8 text")]
    PathNotUtf8 {
        /// The path.
        path: PathBuf,
    },
    /// A path is not a valid absolute path.
    #[error("the path {path:?} is not a valid absolute path")]
    Path {
        /// The path.
        path: PathBuf,
        /// What is wrong with it.
        source: InvalidValue,
    },
    /// A file the adapter asked for cannot be written.
    #[error("cannot write the file {path:?} of the run")]
    LayDown {
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
    /// A sandboxed run's temporary directory leaves too little room for a daemon socket path.
    #[error(
        "the temporary directory {path:?} of the sandboxed run is {length} bytes long, at most {max} bytes allowed for a daemon socket"
    )]
    SandboxTemporaryDirTooLong {
        /// The run's temporary directory.
        path: PathBuf,
        /// Length of the path in bytes.
        length: usize,
        /// Longest path allowed so a daemon socket path fits.
        max: usize,
    },
    /// The worktree's `info/exclude` cannot be found or written.
    #[error("cannot keep files of the run out of git in {worktree:?}")]
    Exclude {
        /// The worktree.
        worktree: PathBuf,
        /// What went wrong.
        source: ExcludeCause,
    },
    /// A name of an environment variable of the program is not valid.
    #[error("{name:?} is not a valid name of an environment variable")]
    EnvName {
        /// The name.
        name: &'static str,
        /// What is wrong with it.
        source: InvalidValue,
    },
    /// The run's git configuration has no free slot or an invalid `GIT_CONFIG_COUNT`.
    #[error("the run's git configuration has no free slot or a bad count {count:?}")]
    GitConfigSlots {
        /// The invalid or out-of-range `GIT_CONFIG_COUNT` value.
        count: String,
    },
    /// The directories of `[binaries] agent_path` cannot be made a `PATH`.
    #[error("cannot make a PATH of the directories of agent_path")]
    AgentPath {
        /// What the standard library refused.
        source: std::env::JoinPathsError,
    },
    /// A variable of the text that points to the prompt file is not valid.
    #[error("a variable of the text that points to the prompt file is not valid")]
    PromptFileVariable {
        /// What is wrong with the name.
        source: VariablesError,
    },
    /// The text that sends the agent to its prompt file cannot be rendered.
    #[error("cannot render the text that points to the prompt file")]
    PromptFile {
        /// What went wrong.
        source: RenderTextError,
    },
    /// The strict reader program list could not be rendered.
    #[error("cannot render strict reader programs")]
    StrictPrograms {
        /// The catalog rendering failure.
        source: RenderTextError,
    },
    /// The strict reader program variable could not be constructed.
    #[error("cannot construct strict reader program variables")]
    StrictProgramsVariable {
        /// The rejected variable name.
        source: VariablesError,
    },
    /// The process could not be started.
    #[error("cannot start the {cli} run of {task}")]
    Spawn {
        /// The task.
        task: TaskId,
        /// The CLI.
        cli: CliKind,
        /// What the supervisor said.
        source: ProcessError,
    },
    /// The process could not be waited for, watched or stopped.
    #[error("cannot supervise the run of {task}")]
    Supervise {
        /// The task.
        task: TaskId,
        /// What the supervisor said.
        source: ProcessError,
    },
    /// The output of the run cannot be read.
    #[error("cannot read the output file {path:?} of the run")]
    Output {
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
    /// The end of the run cannot be classified.
    #[error("cannot classify the end of the run of {task}")]
    Classify {
        /// The task.
        task: TaskId,
        /// What the classifier refused.
        source: ClassifyError,
    },
    /// The time of the clock cannot be a timestamp.
    #[error("the clock gives a time that cannot be recorded")]
    Clock(#[from] InvalidTimestamp),
    /// The state of the home cannot be read, so how the run's team publishes its items is unknown.
    #[error("cannot read the state of the home to know how the run's team publishes")]
    State {
        /// What went wrong.
        source: StoreError,
    },
    /// The host OS or kernel lacks the Landlock support required by the agent's sandbox mode.
    #[error("sandbox unavailable for {task} (agent {agent})")]
    SandboxUnavailable {
        /// The task that could not start.
        task: TaskId,
        /// The agent whose sandbox mode could not be enforced.
        agent: String,
        /// Why the host cannot enforce the requested sandbox.
        #[source]
        source: crate::sandbox::SandboxUnavailableError,
    },
    /// `HOME` is not set in the run's environment or the daemon's environment, so sandbox places cannot be computed.
    #[error("HOME is not set in the environment for sandboxed task {task}")]
    SandboxHomeMissing {
        /// The task that could not start.
        task: TaskId,
    },
    /// The computed sandbox rules cannot be serialized to JSON.
    #[error("cannot serialize sandbox rules for {task}")]
    SandboxRulesSerialize {
        /// The task whose rules could not be serialized.
        task: TaskId,
        /// Serializer failure.
        #[source]
        source: serde_json::Error,
    },
    /// The generated sandbox rules failed validation against the shared contract.
    #[error("generated sandbox rules for {task} failed validation")]
    SandboxRulesInvalid {
        /// The task whose rules failed validation.
        task: TaskId,
        /// Validation failure.
        #[source]
        source: crate::sandbox::RulesError,
    },
    /// The directory of the agent's own branches could not be created before a sandboxed start.
    #[error("cannot create the branch directory {path:?} for sandboxed task {task}")]
    SandboxRefDir {
        /// The task that could not start.
        task: TaskId,
        /// The directory that could not be created.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: std::io::Error,
    },
    /// The branch checked out in the worktree of a sandboxed task could not be read before its start.
    #[error("cannot read the checked-out branch of sandboxed task {task}")]
    SandboxBranch {
        /// The task that could not start.
        task: TaskId,
        /// Why git failed.
        #[source]
        source: GitError,
    },
    /// The path to the `agent` binary used as the `sandbox-exec` wrapper is not a valid program name.
    #[error("sandbox wrapper path {path:?} is not a valid program")]
    SandboxProgram {
        /// Path to the `agent` executable.
        path: PathBuf,
        /// Validation failure.
        #[source]
        source: InvalidValue,
    },
}

/// Why the file `info/exclude` of a worktree cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum ExcludeCause {
    /// Git cannot say where the file is.
    #[error("git cannot say where info/exclude is")]
    Git(#[from] GitError),
    /// The file cannot be read or written.
    #[error("the file {path:?} cannot be read or written")]
    Io {
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
}

/// The callsite for directly constructed model CLI operation spans.
static MODEL_CLI_CALLSITE: tracing::callsite::DefaultCallsite =
    tracing::callsite::DefaultCallsite::new(&MODEL_CLI_METADATA);

/// The stable metadata and scope fields of a model CLI operation span.
static MODEL_CLI_METADATA: tracing::Metadata<'static> = tracing::Metadata::new(
    "model_cli",
    module_path!(),
    tracing::Level::DEBUG,
    Some(file!()),
    Some(line!()),
    Some(module_path!()),
    tracing::field::FieldSet::new(
        &["task", "run", "cli"],
        tracing::callsite::Identifier(&MODEL_CLI_CALLSITE),
    ),
    tracing::metadata::Kind::SPAN,
);

/// Opens a model operation span without consulting the process-wide macro-interest cache.
fn model_cli_span(task: &TaskId, run: &RunId, cli: &str) -> tracing::Span {
    crate::history::ensure_scoped_callsites();
    let task = task.to_string();
    let run = run.to_string();
    let task_text = task.as_str();
    let run_text = run.as_str();
    let fields = MODEL_CLI_METADATA.fields();
    let field_list = fields.iter().collect::<Vec<_>>();
    let [task_field, run_field, cli_field] = field_list.as_slice() else {
        // The static metadata and this destructuring must change together.
        return tracing::Span::none();
    };
    let entries = [
        (task_field, Some(&task_text as &dyn tracing::field::Value)),
        (run_field, Some(&run_text as &dyn tracing::field::Value)),
        (cli_field, Some(&cli as &dyn tracing::field::Value)),
    ];
    tracing::Span::new(&MODEL_CLI_METADATA, &fields.value_set(&entries))
}

/// Classifies a completed stream and records bounded projections, never its raw output or pause evidence.
fn classify_and_log(
    output: &RunOutput,
    finish: RunFinish,
    context: &LimitContext<'_>,
) -> Result<Classified, ClassifyError> {
    let classified = classify_outcome(output, finish, context)?;
    let input = json!({
        "stream": match output.stream {
            agent_core::cli::StreamOutcome::Succeeded => "succeeded",
            agent_core::cli::StreamOutcome::Failed => "failed",
            agent_core::cli::StreamOutcome::Incomplete => "incomplete",
            agent_core::cli::StreamOutcome::TurnLimit => "turn_limit",
        },
        "exit": match finish.exit {
            ExitStatus::Code(code) => json!({"code": code}),
            ExitStatus::Signal => json!("signal"),
        },
        "stopped_by": match finish.stopped_by {
            StoppedBy::Nobody => "nobody",
            StoppedBy::Watchdog => "watchdog",
            StoppedBy::Human => "human",
        },
        "now": context.now,
        "local_offset_seconds": context.local_offset.whole_seconds(),
    });
    let result = json!({
        "end": &classified.end,
        "pause": classified.pause.as_ref().map(|pause| json!({
            "until": &pause.until,
            "reason": pause.reason.to_string(),
        })),
    });
    log_decision("classify_outcome", &input, &result);
    Ok(classified)
}

/// Carries out runs of model CLIs.
#[derive(Debug, Clone)]
pub struct RunEngine {
    /// What the engine is made of.
    parts: EngineParts,
    /// Optional live authority; absent until daemon activation in part c.
    control_tokens: Option<crate::control_tokens::RunTokens>,
    /// Where the launch, the steps and the changes of every run are recorded; off unless [`RunEngine::with_history`].
    history: History,
    /// The count of the sessions its runs made of code without Serena, by session: a session that goes on in a resumed
    /// run keeps its count, and is reminded no more than once.
    serena_sessions: Arc<Mutex<BTreeMap<String, SessionTally>>>,
    /// The reminders that came due while runs went on and that the daemon has not taken yet, oldest first. A reminder is
    /// put on the bus while its run goes on, so it is handed over at once, in memory, and not read back from the history.
    due_reminders: Arc<Mutex<Vec<DueReminder>>>,
    /// The readings of rate-limit windows that ended runs showed and the daemon has not taken yet, oldest first.
    shown_readings: Arc<Mutex<Vec<RunReadings>>>,
    /// Optional injected Landlock kernel support probe result; `None` probes the running host.
    kernel_support: Option<crate::sandbox::KernelSupport>,
    /// Directory of the prompt files passed to every run in `AGENTS_PROMPTS_DIR`; `None` leaves the variable unset in
    /// the launch environment (so any value in the process environment is inherited).
    prompts_dir: Option<PathBuf>,
    /// Shared daemon factory binding task worktree Git commands to recorded creation identities.
    task_git: Option<crate::git::task::TaskGit>,
    /// Active cgroup v2 tree used to isolate each run when `[limits] run_*` limits are applied.
    cgroup_tree: Option<Arc<crate::cgroup::CgroupTree>>,
    /// Most recent cgroup limit hit per task, taken once by the daemon when settling the finished run.
    run_limit_hits: Arc<Mutex<BTreeMap<TaskId, agent_core::cgroup::RunLimitHit>>>,
}

impl RunEngine {
    /// An engine made of `parts`.
    #[must_use]
    pub fn new(parts: EngineParts) -> Self {
        Self {
            parts,
            history: History::disabled(),
            control_tokens: None,
            serena_sessions: Arc::new(Mutex::new(BTreeMap::new())),
            due_reminders: Arc::new(Mutex::new(Vec::new())),
            shown_readings: Arc::new(Mutex::new(Vec::new())),
            kernel_support: None,
            prompts_dir: None,
            task_git: None,
            cgroup_tree: None,
            run_limit_hits: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// The same engine, isolating every run in a per-run cgroup under `tree`.
    #[must_use]
    pub fn with_cgroup_tree(mut self, tree: Arc<crate::cgroup::CgroupTree>) -> Self {
        self.cgroup_tree = Some(tree);
        self
    }

    /// The same engine, using `support` as the Landlock kernel probe result instead of probing the running host.
    #[must_use]
    pub fn with_kernel_support(mut self, support: crate::sandbox::KernelSupport) -> Self {
        self.kernel_support = Some(support);
        self
    }

    /// The same engine, passing `prompts_dir` as `AGENTS_PROMPTS_DIR` to every run it starts.
    #[must_use]
    pub fn with_prompts_dir(mut self, prompts_dir: PathBuf) -> Self {
        self.prompts_dir = Some(prompts_dir);
        self
    }

    /// The configured directory containing the harness executable.
    #[must_use]
    pub fn agent_binary_dir(&self) -> &AbsolutePath {
        &self.parts.agent_binary_dir
    }

    /// The readings of rate-limit windows that the runs ended since the last call showed, oldest first, each once.
    #[must_use]
    pub fn take_readings(&self) -> Vec<RunReadings> {
        // A poisoned lock still holds consistent data: the list is only ever appended to and emptied whole.
        std::mem::take(
            &mut *self
                .shown_readings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// The reminders that came due since the last call, oldest first, each once: the run of each is going on, and the
    /// caller puts the reminder on the bus for it.
    #[must_use]
    pub fn take_due_reminders(&self) -> Vec<DueReminder> {
        // A poisoned lock still holds consistent data: the list is only ever appended to and emptied whole.
        std::mem::take(
            &mut *self
                .due_reminders
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Takes the cgroup limit hit recorded for the most recent finished run of `task`, if any.
    #[must_use]
    pub fn take_run_limit_hit(&self, task: &TaskId) -> Option<agent_core::cgroup::RunLimitHit> {
        // A poisoned lock still holds consistent data: the map is only inserted into and removed from per task.
        self.run_limit_hits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(task)
    }

    /// Enables credentials only for run processes, with authority scoped to their lifetime.
    #[must_use]
    pub fn with_control_tokens(mut self, tokens: crate::control_tokens::RunTokens) -> Self {
        self.history.use_runtime_secrets(tokens.secrets());
        self.control_tokens = Some(tokens);
        self
    }

    /// The same engine, recording what its runs do in `history`: how each process was started, every step, and what the
    /// run changed.
    #[must_use]
    pub fn with_history(mut self, history: History) -> Self {
        if let Some(tokens) = &self.control_tokens {
            history.use_runtime_secrets(tokens.secrets());
        }
        self.history = history;
        self
    }

    /// The same engine, binding every worktree Git command to `task_git`.
    #[must_use]
    pub fn with_task_git(mut self, task_git: crate::git::task::TaskGit) -> Self {
        self.task_git = Some(task_git);
        self
    }

    /// Binds every worktree Git command to `task_git` if no factory was attached yet.
    pub fn attach_task_git_if_unset(&mut self, task_git: crate::git::task::TaskGit) {
        if self.task_git.is_none() {
            self.task_git = Some(task_git);
        }
    }

    /// Returns a bound Git handle for `job` when `task_git` is configured, else a standalone lookup handle.
    fn git_for(&self, job: &RunJob) -> crate::git::Git {
        match &self.task_git {
            Some(factory) => factory.git(&job.task, &job.working_dir, launch::lookup_identity()),
            None => launch::lookup_git(&job.working_dir),
        }
    }

    /// Fails the run when a sticky Git boundary refusal was recorded for `task`.
    fn check_task_git(&self, task: &TaskId) -> Result<(), RunError> {
        if let Some(factory) = &self.task_git {
            factory.check(task).map_err(RunError::GitBoundary)?;
        }
        Ok(())
    }

    /// The watch of the session `job` is of: fresh for a new session, and for a resumed one the tally its earlier runs
    /// kept in this engine, or, after a restart of the daemon, the count the history holds for the session. `None` when
    /// the run has no Serena or the reminder is off.
    async fn serena_watch(&self, job: &RunJob) -> Option<SessionWatch> {
        let after = remind_after(job, &self.parts.config, self.parts.store.home())?;
        if !matches!(job.mode, RunMode::Resume { .. }) {
            return SessionWatch::new(Some(after));
        }
        let key = session_key(&job.mode);
        if let Some(tally) = self.serena_tally(&key) {
            return Some(SessionWatch::resumed(tally));
        }
        if self.history.is_disabled() {
            return SessionWatch::new(Some(after));
        }
        let path = self.parts.store.home().history_file();
        let task = job.task.clone();
        let session = key.clone();
        let read = tokio::task::spawn_blocking(move || SessionWatch::from_history(&path, &task, &session)).await;
        match read {
            Ok(Ok(watch)) => Some(watch),
            // A session whose count cannot be read counts anew: it may be reminded once more, which is told.
            Ok(Err(error)) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %job.task,
                    run = %job.run,
                    error = %error_chain(&error),
                    "the count of the resumed session cannot be read from the history: it counts anew"
                );
                SessionWatch::new(Some(after))
            }
            Err(error) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %job.task,
                    run = %job.run,
                    error = %error_chain(&error),
                    "the read of the count of the resumed session failed: it counts anew"
                );
                SessionWatch::new(Some(after))
            }
        }
    }

    /// The tally of the session `key` the engine has kept so far, if any.
    fn serena_tally(&self, key: &str) -> Option<SessionTally> {
        // A poisoned lock still holds consistent data: the map is only ever replaced whole.
        self.serena_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .copied()
    }

    /// Keeps `tally` as the count of the session `key`.
    fn keep_tally(&self, key: &str, tally: SessionTally) {
        // A poisoned lock still holds consistent data: the map is only ever replaced whole.
        self.serena_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.to_owned(), tally);
    }

    /// Carries out `job` and returns how it ended.
    ///
    /// Cancelling `cancel` stops the process (its whole group) and returns [`RunVerdict::Interrupted`].
    ///
    /// # Errors
    /// [`RunError`]: the run could not be built, started, followed or classified. A process that was started is
    /// stopped when the error is returned.
    pub async fn run(&self, job: RunJob, cancel: &CancellationToken) -> Result<RunVerdict, RunError> {
        self.run_held(job, cancel, &WatchdogHold::new()).await
    }

    /// Carries out `job` like [`RunEngine::run_held`], for an agent that runs with `account`: the environment of the run
    /// holds the account's variables and secrets.
    ///
    /// # Errors
    /// [`RunError`], as for [`RunEngine::run`].
    pub async fn run_held_as(
        &self,
        job: RunJob,
        account: Option<&agent_core::config::AccountName>,
        cancel: &CancellationToken,
        hold: &WatchdogHold,
    ) -> Result<RunVerdict, RunError> {
        self.run_held_with(job, account, None, cancel, hold).await
    }

    /// Carries out `job` like [`RunEngine::run_held_as`], with explicit sandbox context for computing
    /// `sandbox-rules.json` (used by the daemon for both team tasks and pool workers).
    ///
    /// # Errors
    /// [`RunError`], as for [`RunEngine::run`], including [`RunError::SandboxUnavailable`] when the host lacks the
    /// Landlock support required by the agent's sandbox mode.
    pub async fn run_held_with_sandbox(
        &self,
        job: RunJob,
        account: Option<&agent_core::config::AccountName>,
        sandbox: Option<&SandboxRunContext>,
        cancel: &CancellationToken,
        hold: &WatchdogHold,
    ) -> Result<RunVerdict, RunError> {
        self.run_held_with(job, account, sandbox, cancel, hold).await
    }

    /// Carries out `job` like [`RunEngine::run`], with the watchdog held off while `hold` is held: the run is never
    /// taken for hung then, and its silence is counted from the moment the hold ended.
    ///
    /// # Errors
    /// [`RunError`], as for [`RunEngine::run`].
    pub async fn run_held(
        &self,
        job: RunJob,
        cancel: &CancellationToken,
        hold: &WatchdogHold,
    ) -> Result<RunVerdict, RunError> {
        self.run_held_with(job, None, None, cancel, hold).await
    }

    /// The run of [`RunEngine::run_held`], [`RunEngine::run_held_as`], and [`RunEngine::run_held_with_sandbox`],
    /// logged as one outside call.
    async fn run_held_with(
        &self,
        job: RunJob,
        account: Option<&agent_core::config::AccountName>,
        sandbox: Option<&SandboxRunContext>,
        cancel: &CancellationToken,
        hold: &WatchdogHold,
    ) -> Result<RunVerdict, RunError> {
        let started = std::time::Instant::now();
        let tool = job.cli.as_str();
        let span = model_cli_span(&job.task, &job.run, tool);
        let operation = async {
            let result = self.run_held_lifecycle(job, account, sandbox, cancel, hold).await;
            let (exit_code, outcome) = match &result {
                Ok(RunVerdict::Finished(run)) => {
                    let code = match run.finish.exit {
                        ExitStatus::Code(code) => Some(code),
                        ExitStatus::Signal => None,
                    };
                    let outcome = if code == Some(0) { "ok" } else { "failed" };
                    (code, outcome)
                }
                Ok(RunVerdict::Interrupted { .. }) => (None, "cancelled"),
                Err(_) => (None, "error"),
            };
            crate::history::log_outside_call(tool, "run", started.elapsed(), exit_code, outcome);
            result
        };
        tracing::Instrument::instrument(operation, span).await
    }

    /// Prepares the launch specification for `job` and applies any configured `AGENTS_PROMPTS_DIR` override.
    async fn prepare_launch(
        &self,
        job: &RunJob,
        git: &crate::git::Git,
        account: Option<&agent_core::config::AccountName>,
        sandbox: Option<&SandboxRunContext>,
        cgroup_dir: Option<&Path>,
    ) -> Result<(launch::Launch, StartHeads), RunError> {
        let mut launch = launch::prepare_with_git_and_cgroup(
            &self.parts,
            job,
            git,
            account,
            sandbox,
            self.kernel_support,
            cgroup_dir,
        )
        .await?;
        if let Some(prompts_dir) = self.prompts_dir.as_deref() {
            launch::set_prompts_dir(&mut launch, prompts_dir)?;
        }
        let heads = StartHeads {
            recorded: self.head_of_worktree(job, git).await,
            judged_from: second_look::start_of(&self.parts, job, git).await,
        };
        self.check_task_git(&job.task)?;
        Ok((launch, heads))
    }

    /// Keeps the optional credential lease alive alongside the prepared launch.
    async fn prepare_run_launch(
        &self,
        job: &RunJob,
        git: &crate::git::Git,
        account: Option<&agent_core::config::AccountName>,
        sandbox: Option<&SandboxRunContext>,
        cgroup_dir: Option<&Path>,
    ) -> Result<(launch::Launch, StartHeads, Option<crate::control_tokens::RunLease>), RunError> {
        // The lease spans preparation, execution and cleanup; every early return revokes authority.
        let credential = self
            .control_tokens
            .as_ref()
            .map(|tokens| tokens.issue(&job.task, &job.run))
            .transpose()
            .map_err(|source| RunError::Credential {
                task: job.task.clone(),
                source,
            })?;
        let (mut launch, start_heads) = self.prepare_launch(job, git, account, sandbox, cgroup_dir).await?;
        if let Some(credential) = &credential {
            launch::set_run_credentials(&mut launch, job, self.parts.store.home().root(), credential.token())?;
            self.store_run_token(job, credential.token()).await?;
        }
        Ok((launch, start_heads, credential))
    }

    /// Writes the token of the run to its token file before its CLI starts, so that a daemon that dies during the run
    /// leaves the token where its next start looks for it. A failure stops the launch: no CLI runs without its file.
    async fn store_run_token(&self, job: &RunJob, token: &agent_core::protocol::ControlToken) -> Result<(), RunError> {
        let home = self.parts.store.home().root().to_path_buf();
        let run = job.run.clone();
        let token = token.clone();
        let written =
            tokio::task::spawn_blocking(move || crate::control_tokens::write_run_token(&home, &run, &token)).await;
        match written {
            Ok(Ok(())) => Ok(()),
            Ok(Err(source)) => Err(RunError::Credential {
                task: job.task.clone(),
                source,
            }),
            Err(error) => Err(RunError::Credential {
                task: job.task.clone(),
                source: crate::control_tokens::TokenError::Write {
                    path: crate::control_tokens::run_token_dir(self.parts.store.home().root()),
                    source: std::io::Error::other(error),
                },
            }),
        }
    }

    /// Creates this run's cgroup directory when per-run limits are active.
    async fn create_run_cgroup(&self, job: &RunJob) -> Result<Option<crate::cgroup::RunCgroup>, RunError> {
        let Some(tree) = &self.cgroup_tree else {
            return Ok(None);
        };
        let tree = Arc::clone(tree);
        let task = job.task.clone();
        let run = job.run.clone();
        let created = tokio::task::spawn_blocking(move || tree.create_run(&task, &run)).await;
        match created {
            Ok(Ok(cgroup)) => Ok(Some(cgroup)),
            Ok(Err(source)) => Err(RunError::CgroupCreate {
                task: job.task.clone(),
                source,
            }),
            Err(source) => Err(RunError::CgroupCreateTask {
                task: job.task.clone(),
                source,
            }),
        }
    }

    /// Removes the task's active `run-cgroup` marker file, logging any non-NotFound I/O error.
    async fn remove_run_cgroup_marker(&self, job: &RunJob, message: &str) {
        let marker = self.parts.store.home().task_run_cgroup_file(&job.task);
        if let Err(error) = tokio::fs::remove_file(&marker).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                event = agent_core::log::LogEvent::RunCgroupFailed.as_str(),
                task = %job.task,
                run = %job.run,
                path = %marker.display(),
                error = %error,
                "{message}"
            );
        }
    }

    /// Removes the task's active cgroup marker and tears down `run_cgroup`; returns event counts read before
    /// teardown, logging failures without changing the run result.
    async fn finish_run_cgroup(
        &self,
        job: &RunJob,
        run_cgroup: crate::cgroup::RunCgroup,
    ) -> Option<crate::cgroup::RunCgroupEvents> {
        self.remove_run_cgroup_marker(job, "failed to remove active run cgroup marker")
            .await;
        match tokio::task::spawn_blocking(move || {
            let events = run_cgroup.read_events();
            let finish_result = run_cgroup.finish();
            (events, finish_result)
        })
        .await
        {
            Ok((_, Ok(events))) => Some(events),
            Ok((events, Err(error))) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::RunCgroupFailed.as_str(),
                    task = %job.task,
                    run = %job.run,
                    error = %crate::process::error_chain(&error),
                    "failed to finish run cgroup"
                );
                Some(events)
            }
            Err(error) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::RunCgroupFailed.as_str(),
                    task = %job.task,
                    run = %job.run,
                    error = %crate::process::error_chain(&error),
                    "run cgroup finish task failed"
                );
                None
            }
        }
    }

    /// Stores `hit` in memory for the daemon and writes or clears `tasks/<task>/run-limit-hit` for `agent status`.
    async fn record_run_limit_hit(&self, job: &RunJob, hit: Option<agent_core::cgroup::RunLimitHit>) {
        {
            let mut hits = self
                .run_limit_hits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match hit {
                Some(hit) => {
                    hits.insert(job.task.clone(), hit);
                }
                None => {
                    hits.remove(&job.task);
                }
            }
        }
        let path = self.parts.store.home().task_run_limit_hit_file(&job.task);
        match hit {
            Some(hit) => {
                if let Some(parent) = path.parent()
                    && let Err(error) = tokio::fs::create_dir_all(parent).await
                {
                    tracing::warn!(
                        event = agent_core::log::LogEvent::RunCgroupFailed.as_str(),
                        task = %job.task,
                        run = %job.run,
                        path = %parent.display(),
                        error = %error,
                        "failed to create directory for run limit hit marker"
                    );
                    return;
                }
                if let Err(error) = tokio::fs::write(&path, format!("{}\n", hit.message())).await {
                    tracing::warn!(
                        event = agent_core::log::LogEvent::RunCgroupFailed.as_str(),
                        task = %job.task,
                        run = %job.run,
                        path = %path.display(),
                        error = %error,
                        "failed to write run limit hit marker"
                    );
                }
            }
            None => {
                if let Err(error) = tokio::fs::remove_file(&path).await
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(
                        event = agent_core::log::LogEvent::RunCgroupFailed.as_str(),
                        task = %job.task,
                        run = %job.run,
                        path = %path.display(),
                        error = %error,
                        "failed to remove stale run limit hit marker"
                    );
                }
            }
        }
    }

    /// Carries out the process lifecycle whose completion is logged by [`Self::run_held`].
    async fn run_held_lifecycle(
        &self,
        job: RunJob,
        account: Option<&agent_core::config::AccountName>,
        sandbox: Option<&SandboxRunContext>,
        cancel: &CancellationToken,
        hold: &WatchdogHold,
    ) -> Result<RunVerdict, RunError> {
        let git = self.git_for(&job);
        // Clear any stale limit-hit marker before the new run starts (also covers `create_run_cgroup` errors).
        self.record_run_limit_hit(&job, None).await;
        let run_cgroup = self.create_run_cgroup(&job).await?;
        let cgroup_dir = run_cgroup.as_ref().map(crate::cgroup::RunCgroup::path);
        let result = async {
            if let Some(dir) = cgroup_dir {
                let marker = self.parts.store.home().task_run_cgroup_file(&job.task);
                if let Some(parent) = marker.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(|source| RunError::LayDown {
                            path: parent.to_path_buf(),
                            source,
                        })?;
                }
                tokio::fs::write(&marker, format!("{}\n", dir.display()))
                    .await
                    .map_err(|source| RunError::LayDown { path: marker, source })?;
            } else {
                self.remove_run_cgroup_marker(&job, "failed to clear stale run cgroup marker before non-cgroup run")
                    .await;
            }
            let (mut launch, start_heads, credential) = self
                .prepare_run_launch(&job, &git, account, sandbox, cgroup_dir)
                .await?;
            // Every return of the run, error or not, reaches the cleanup below: the run's files lose its token before
            // its token file is removed.
            let snapshot = match launch.settings_plan.take() {
                Some(plan) => plan.snapshot().await.map(Some),
                None => Ok(None),
            };
            let (result, settings_copy) = match snapshot {
                Ok(copy) => (
                    self.run_launched(&job, &git, launch, start_heads, cancel, hold).await,
                    copy,
                ),
                Err(error) => (Err(error), None),
            };
            let settings_result = match settings_copy {
                Some(copy) => copy.finish().await,
                None => Ok(()),
            };
            if let Some(credential) = &credential {
                self.end_run_token(&job, credential.token()).await;
            }
            if let Err(error) = settings_result {
                if let Err(prior) = result {
                    // Repair failure takes precedence; preserve the earlier failure during cleanup in diagnostics.
                    tracing::warn!(task = %job.task, run = %job.run, error = %crate::process::error_chain(&prior), "run failed before CLI settings cleanup");
                }
                return Err(error);
            }
            result
        }
        .await;
        let cgroup_events = if let Some(cgroup) = run_cgroup {
            self.finish_run_cgroup(&job, cgroup).await
        } else {
            None
        };
        if let Ok(RunVerdict::Finished(ref finished)) = result {
            let limit_hit = agent_core::cgroup::run_limit_hit(
                finished.finish.exit,
                cgroup_events,
                self.parts.config.limits().run_limits(),
            );
            self.record_run_limit_hit(&job, limit_hit).await;
        } else {
            self.record_run_limit_hit(&job, None).await;
        }
        result
    }

    /// Carries a prepared launch to the end of its process, or to its cancellation, and returns what the run came to.
    async fn run_launched(
        &self,
        job: &RunJob,
        git: &crate::git::Git,
        launch: launch::Launch,
        start_heads: StartHeads,
        cancel: &CancellationToken,
        hold: &WatchdogHold,
    ) -> Result<RunVerdict, RunError> {
        let stdout = launch.process.stdout_file.clone();
        let stderr = launch.process.stderr_file.clone();
        let process = self
            .parts
            .supervisor
            .spawn(&launch.process)
            .await
            .map_err(|source| RunError::Spawn {
                task: job.task.clone(),
                cli: job.cli,
                source,
            })?;
        self.record_launch(job, &launch, start_heads.recorded.clone());
        let mut follow = Follow {
            engine: self,
            task: &job.task,
            run: &job.run,
            tail: OutputTail::new(stdout),
            parser: launch.parser,
            known_session: match &job.mode {
                RunMode::Resume { session_id } => Some(session_id.clone()),
                RunMode::New { session_id } if job.cli == CliKind::Claude => Some(session_id.clone()),
                RunMode::New { .. } => None,
            },
            watch: self.serena_watch(job).await,
            session_key: session_key(&job.mode),
            after: remind_after(job, &self.parts.config, self.parts.store.home()),
            cli: job.cli,
            steps: 0,
            calls: call_steps::CallSteps::default(),
            loop_failures: LoopFailures::new(self.parts.config.watchdog().loop_failures),
            progress: Progress::Nothing,
            used_tool: false,
            unreadable: Unreadable::default(),
            written_context: None,
        };
        let stopped_by = self.supervise(job, process, &mut follow, cancel, hold).await?;
        follow.drain().await?;
        follow.report_unfinished()?;
        let readings = match self.rollout_lookup(job, &launch.process.env, &*follow.parser)? {
            Some(lookup) => read_rollout(job, lookup).await,
            None => follow.parser.readings(),
        };
        self.keep_shown_readings(job, &readings)?;
        let ended = match &stopped_by {
            Ended::By(_, exit) => Some(exit),
            Ended::Cancelled => None,
        };
        self.record_process_end(job, git, start_heads, follow.parser.usage(), ended)
            .await;
        self.check_task_git(&job.task)?;
        let stderr = read_end(&stderr).await?;
        follow.unreadable.report(job);
        let usage = follow.parser.usage();
        let output = follow.parser.finish(&stderr, self.parts.config.limits().tail_lines);
        self.record_outcome(job, usage, output.final_message.clone()).await;
        let (stopped_by, exit) = match stopped_by {
            Ended::Cancelled => {
                return Ok(RunVerdict::Interrupted {
                    session: output.session_id,
                });
            }
            Ended::By(stopped_by, exit) => (stopped_by, exit),
        };
        let finish = RunFinish {
            exit: match exit {
                ExitReport::Exited { code } => ExitStatus::Code(code),
                ExitReport::Signaled { .. } => ExitStatus::Signal,
            },
            stopped_by,
        };
        let context = LimitContext {
            limits: self.parts.config.limits(),
            now: Timestamp::now(&self.parts.clock)?,
            local_offset: self.parts.local_offset,
        };
        let classified = classify_and_log(&output, finish, &context).map_err(|source| RunError::Classify {
            task: job.task.clone(),
            source,
        })?;
        Ok(RunVerdict::Finished(Box::new(FinishedRun {
            classified,
            finish,
            session: output.session_id,
            final_message: output.final_message,
            progress: follow.progress,
            used_tool: follow.used_tool,
        })))
    }

    /// The place of the readings a Codex run leaves, when its stream shows none: the session file in the Codex home of
    /// the run. `None` for every other run, which keeps the readings its parser showed.
    fn rollout_lookup(
        &self,
        job: &RunJob,
        env: &BTreeMap<EnvName, String>,
        parser: &dyn OutputParser,
    ) -> Result<Option<RolloutLookup>, RunError> {
        if job.cli != CliKind::Codex || !parser.readings().is_empty() {
            return Ok(None);
        }
        let session = match &job.mode {
            RunMode::Resume { session_id } => session_id.clone(),
            RunMode::New { .. } => match parser.session() {
                Some(session) => session.clone(),
                None => return Ok(None),
            },
        };
        // The run's own CODEX_HOME needs no home directory; HOME is read only for the default `~/.codex`.
        let codex_home = if let Some(dir) = codex_home_of_env(env) {
            dir
        } else {
            let Some(home) = std::env::var_os("HOME") else {
                // Without a home there is no default Codex home: the run keeps no readings, and the log says why.
                tracing::warn!(
                    event = agent_core::log::LogEvent::CliOutputUnreadable.as_str(),
                    task = %job.task,
                    run = %job.run,
                    "HOME is not set and the run sets no CODEX_HOME: the Codex session file cannot be found"
                );
                return Ok(None);
            };
            codex_home(env, Path::new(&home))
        };
        let today = Timestamp::now(&self.parts.clock)?
            .as_utc()
            .to_offset(self.parts.local_offset)
            .date();
        Ok(Some(RolloutLookup {
            codex_home,
            session,
            today,
        }))
    }

    /// Hands the daemon the `readings` the run of `job` showed, when it showed any, with the time it ended.
    fn keep_shown_readings(&self, job: &RunJob, readings: &[LimitReading]) -> Result<(), RunError> {
        if readings.is_empty() {
            return Ok(());
        }
        let read_at = Timestamp::now(&self.parts.clock)?;
        self.shown_readings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RunReadings {
                task: job.task.clone(),
                read_at,
                readings: readings.to_vec(),
            });
        Ok(())
    }

    /// Waits for the run of `job` to end — it goes silent, is cancelled, or exits — feeding its output to `follow`,
    /// and returns how it ended. The rest of the leader's process group is stopped once the run is over, consuming
    /// the process.
    async fn supervise(
        &self,
        job: &RunJob,
        mut process: RunningProcess,
        follow: &mut Follow<'_>,
        cancel: &CancellationToken,
        hold: &WatchdogHold,
    ) -> Result<Ended, RunError> {
        let supervise = |source| RunError::Supervise {
            task: job.task.clone(),
            source,
        };
        let mut tick = tokio::time::interval(self.parts.timings.poll.max(MIN_POLL));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let event = tokio::select! {
                exit = process.wait() => Watched::Exited(exit),
                () = cancel.cancelled() => Watched::Cancelled,
                _ = tick.tick() => Watched::Tick,
            };
            match event {
                Watched::Exited(exit) => {
                    let exit = exit.map_err(supervise)?;
                    process.stop(self.parts.timings.stop_grace).await.map_err(supervise)?;
                    return Ok(Ended::By(StoppedBy::Nobody, exit));
                }
                Watched::Cancelled => {
                    process.stop(self.parts.timings.stop_grace).await.map_err(supervise)?;
                    return Ok(Ended::Cancelled);
                }
                Watched::Tick => {
                    follow.read_new().await?;
                    if let Some(due) = follow.loop_failures.due() {
                        let report = process.stop(self.parts.timings.stop_grace).await.map_err(supervise)?;
                        follow.record_repeated_failure_stop(&due)?;
                        return Ok(Ended::By(StoppedBy::Watchdog, report.exit));
                    }
                    let last = process.last_activity().await.map_err(supervise)?;
                    // A run that waits for something the daemon does for it is not silent: its limit counts from
                    // the later of its last output and the last time it was held.
                    let last = hold.last_held().map_or(last, |held| last.max(held));
                    if self.is_silent(last) {
                        let report = process.stop(self.parts.timings.stop_grace).await.map_err(supervise)?;
                        return Ok(Ended::By(StoppedBy::Watchdog, report.exit));
                    }
                }
            }
        }
    }

    /// The commit the worktree of `job` is at, for the history; `None` when it is off or git cannot say.
    async fn head_of_worktree(&self, job: &RunJob, git: &crate::git::Git) -> Option<CommitId> {
        if !self.history.is_writing() {
            return None;
        }
        match git
            .clone()
            .with_deadline(tokio::time::Instant::now() + HISTORY_CAPTURE_BUDGET)
            .rev_parse(&Revision::Head)
            .await
        {
            Ok(head) => Some(head),
            Err(error) => {
                self.history
                    .capture_run_failed(&job.run, CaptureKind::Head, &self.parts.clock, &error);
                None
            }
        }
    }

    /// Records how the process of `job` was started: the command line the CLI saw and the names — never the values — of the
    /// environment it was given.
    fn record_launch(&self, job: &RunJob, launch: &launch::Launch, head: Option<CommitId>) {
        if self.history.is_disabled() {
            return;
        }
        let process = &launch.process;
        let at = match Timestamp::now(&self.parts.clock) {
            Ok(at) => at,
            Err(error) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %job.task,
                    run = %job.run,
                    error = %error_chain(&error),
                    "the launch of a run cannot be stamped: the history has none for it"
                );
                self.history.record_lost();
                return;
            }
        };
        let Some(program) = process.program.as_path().to_str() else {
            tracing::warn!(
                event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                task = %job.task,
                run = %job.run,
                "the program of a run is not text: the history has no launch for it"
            );
            self.history.record_lost();
            return;
        };
        self.history.record(Record::Launch(Box::new(Launch {
            run: job.run.clone(),
            at,
            program: program.to_owned(),
            args: process.args.clone(),
            working_dir: process.working_dir.clone(),
            head,
            env_names: process.env.keys().cloned().collect(),
            prompt_in_file: launch.prompt_in_file,
        })));
    }

    /// What a run leaves in the history once its process is gone, also for a run that was cancelled: what it changed,
    /// and what its stream told of its usage. `exit` is how the process ended, `None` for a run that was cancelled: the
    /// engine stopped its process, so there is no exit of its own to tell.
    async fn record_process_end(
        &self,
        job: &RunJob,
        git: &crate::git::Git,
        heads: StartHeads,
        usage: RunUsage,
        exit: Option<&ExitReport>,
    ) {
        self.record_changes(job, git, heads.recorded).await;
        if let Some(from) = heads.judged_from {
            second_look::record_bypassed(&self.parts, job, git, &from).await;
        }
        refusals::record_refused_merges(self.parts.store.home(), &job.task, &job.run).await;
        refusals::record_refused_worker_steps(self.parts.store.home(), &job.task, &job.run).await;
        self.record_usage(job, usage);
        if let Some(exit) = exit {
            self.record_exit(job, *exit);
        }
    }

    /// Writes how the run's process ended to the history. Best-effort: a refused write is logged with its cause, and the
    /// run goes on.
    fn record_exit(&self, job: &RunJob, exit: ExitReport) {
        if self.history.is_disabled() {
            return;
        }
        let records = vec![RunExitRecord {
            run: job.run.clone(),
            exit,
        }];
        if let Err(error) = self.history.persist_exits(records) {
            tracing::warn!(
                event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                task = %job.task,
                run = %job.run,
                error = %error_chain(&error),
                "the exit of a run was not written to the history"
            );
        }
    }

    /// Writes the run's outcome to its own directory. The run's token is removed from the run's files by
    /// [`Self::end_run_token`], which runs after this. Best-effort: a refused write is logged with its cause, and the
    /// owner then reads the size of the session from the history, as it did before the file existed.
    async fn record_outcome(&self, job: &RunJob, usage: RunUsage, final_message: Option<String>) {
        let dir = self.parts.store.home().run_dir(&job.task, &job.run);
        let outcome = outcome::RunOutcome {
            last_context: usage.last_context,
            final_message,
        };
        if let Err(error) = outcome::write_outcome(dir.as_path(), &outcome).await {
            tracing::warn!(
                event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                task = %job.task,
                run = %job.run,
                error = %error_chain(&error),
                "the outcome of a run was not written: the size of its session comes from the history"
            );
        }
    }

    /// Ends the token of a run whose process has ended: cleans the run's files of the token, then removes its token file,
    /// but only when every file is known to be clean; a file that could not be cleaned keeps the token file for the next
    /// start. Best-effort: a failure is logged with its cause and the run's end goes on.
    async fn end_run_token(&self, job: &RunJob, token: &agent_core::protocol::ControlToken) {
        let home = self.parts.store.home().root().to_path_buf();
        let dir = self.parts.store.home().run_dir(&job.task, &job.run);
        let run = job.run.clone();
        let token = token.clone();
        // Files can be large: the copy runs on a blocking thread, not on the runtime's.
        let ended = tokio::task::spawn_blocking(move || -> Result<(), crate::control_tokens::TokenError> {
            if !crate::control_tokens::scrub_files(&token_bearing_files(&dir), &token) {
                return Ok(());
            }
            crate::control_tokens::remove_run_token(&home, &run)
        })
        .await;
        match ended {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(
                event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                task = %job.task,
                run = %job.run,
                error = %error_chain(&error),
                "the token file of a run could not be removed at its end"
            ),
            Err(error) => tracing::warn!(
                event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                task = %job.task,
                run = %job.run,
                error = %error,
                "the files of a run could not be checked for its token: the cleaning task failed"
            ),
        }
    }

    /// Writes what the run's stream told of its usage to the history. Best-effort: a refused write is logged with its cause, and the run goes on.
    fn record_usage(&self, job: &RunJob, usage: RunUsage) {
        // A stream that told nothing of the usage writes no row: a run without a row is "not told" all the same.
        if self.history.is_disabled() || usage == RunUsage::default() {
            return;
        }
        let records = vec![RunUsageRecord {
            run: job.run.clone(),
            usage,
        }];
        if let Err(error) = self.history.persist_usage(records) {
            tracing::warn!(
                event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                task = %job.task,
                run = %job.run,
                error = %error_chain(&error),
                "the usage of a run was not written to the history"
            );
        }
    }

    /// Records what the run changed in its worktree, now that its process is gone: the commits and files between the commit
    /// it started at and the one it ended at, and what it left uncommitted. A worktree git cannot read has none.
    async fn record_changes(&self, job: &RunJob, git: &crate::git::Git, head_before: Option<CommitId>) {
        self.history
            .record_captured(&job.run, CaptureKind::Changes, &self.parts.clock, async {
                let changes = git
                    .clone()
                    .with_deadline(tokio::time::Instant::now() + HISTORY_CAPTURE_BUDGET)
                    .work_changes(head_before.as_ref())
                    .await?;
                Ok::<_, crate::git::GitError>(Record::Changes(Box::new(RunChanges {
                    run: job.run.clone(),
                    head_before,
                    head_after: Some(changes.head_after),
                    commits: changes.commits,
                    files: changes.files,
                    uncommitted: changes.uncommitted,
                })))
            })
            .await;
    }

    /// Whether a process that last showed life at `last` has been silent for the hang limit.
    fn is_silent(&self, last: SystemTime) -> bool {
        // A modification time in the future (the clock was set back) is no silence at all.
        let silent_for = SystemTime::now().duration_since(last).unwrap_or(Duration::ZERO);
        silent_for > self.parts.timings.hang
    }
}

/// The commits a run's worktree was at before its process started, for what is done when it is gone.
struct StartHeads {
    /// The commit the history's record of the run's changes starts from; `None` when the history does not write.
    recorded: Option<CommitId>,
    /// The commit the second look at the run's commits starts from; `None` when it does not apply to the run.
    judged_from: Option<CommitId>,
}

/// What the engine's wait for a run saw.
enum Watched {
    /// The process ended.
    Exited(Result<ExitReport, ProcessError>),
    /// The engine was told to stop.
    Cancelled,
    /// It is time to look at the output.
    Tick,
}

/// How the supervised process came to its end.
enum Ended {
    /// By itself or by the watchdog.
    By(StoppedBy, ExitReport),
    /// Because the engine was cancelled.
    Cancelled,
}

/// The lines of output that could not be read, which are logged once at the end of the run.
#[derive(Debug, Default)]
struct Unreadable {
    /// How many.
    count: u64,
    /// Why the first could not be.
    first: Option<String>,
}

impl Unreadable {
    /// Counts one more.
    fn note(&mut self, error: &OutputError) {
        self.count = self.count.saturating_add(1);
        if self.first.is_none() {
            self.first = Some(error_chain(error));
        }
    }

    /// Logs what was not readable in the run of `job`, if anything.
    fn report(&self, job: &RunJob) {
        if let Some(first) = &self.first {
            tracing::warn!(
                event = agent_core::log::LogEvent::CliOutputUnreadable.as_str(),
                task = %job.task,
                run = %job.run,
                unreadable_lines = self.count,
                first = %first,
                "lines of the output of a run could not be read",
            );
        }
    }
}

/// The count at which the session of `job` is reminded, when the run has Serena and the reminder is not off. The
/// bound comes from the rules file of the repository `job`'s worktree is in; a run outside a worktree uses the
/// global configuration.
fn remind_after(job: &RunJob, config: &Config, home: &Home) -> Option<RemindAfter> {
    let effective = home
        .worktree_of(job.working_dir.as_path())
        .and_then(|(repo, _)| config.repository_config(&repo))
        .unwrap_or(config);
    given_serena(job)
        .then(|| agent_core::config::remind_after(effective))
        .flatten()
}

/// Whether the run `job` is given Serena, the MCP server that finds code through language servers.
fn given_serena(job: &RunJob) -> bool {
    job.mcp_servers.contains_key(&McpServerKind::Serena)
}

/// The key of the session a run is of, for the counts the engine keeps across a session's runs.
fn session_key(mode: &RunMode) -> String {
    match mode {
        RunMode::New { session_id } | RunMode::Resume { session_id } => session_id.as_str().to_owned(),
    }
}

/// What the engine does with the output of one run as it grows.
struct Follow<'a> {
    /// The engine, for the store and the clock.
    engine: &'a RunEngine,
    /// The task, included in diagnostics for unreadable output.
    task: &'a TaskId,
    /// The run, which its steps are recorded for.
    run: &'a RunId,
    /// The standard output file.
    tail: OutputTail,
    /// The adapter's parser.
    parser: Box<dyn OutputParser>,
    /// The session supplied at launch or most recently observed; echoes are not new observations.
    known_session: Option<SessionId>,
    /// The count of the session's searches of code without Serena; `None` for a run without Serena and for a run whose
    /// session was reminded before, which counts no step again.
    watch: Option<SessionWatch>,
    /// The key of the session, under which the engine keeps the count that a resumed run goes on from.
    session_key: String,
    /// The count at which the session is reminded, when the run has Serena and the reminder is not off.
    after: Option<RemindAfter>,
    /// The model CLI, which the log of a reminder names.
    cli: CliKind,
    /// The number of the step being fed: the steps of the run before it, then this one.
    steps: u32,
    /// The steps the parser returned and the ones recorded for them, to record the end of a call as a result.
    calls: call_steps::CallSteps,
    /// The failed ends of one same call in a row, to stop the run when they reach its limit.
    loop_failures: LoopFailures,
    /// Whether an event that is more than the start or an error was seen.
    progress: Progress,
    /// Whether a step that calls a tool was recorded in this run.
    used_tool: bool,
    /// What the parser refused.
    unreadable: Unreadable,
    /// The context this run last wrote to the task's context file; `None` before it wrote one.
    written_context: Option<u64>,
}

impl Follow<'_> {
    /// Gives the step `event` to the count of the session, if the run counts one: the searches of the session when the
    /// reminder came due, or `None`.
    fn note_reminder(&mut self, event: &ActivityEvent) -> Option<u64> {
        let (Some(watch), Some(after)) = (self.watch.as_mut(), self.after) else {
            return None;
        };
        let watched = watch.note(event, after);
        if let Some(tally) = watch.tally() {
            self.engine.keep_tally(&self.session_key, tally);
        }
        let WatchStep::Due { searches } = watched else {
            return None;
        };
        Some(searches)
    }

    /// Logs the reminder of the session at the step `number`, after `searches` searches of code without Serena, and
    /// records it in the history of the run's task.
    fn log_reminder(&self, number: u32, searches: u64) {
        tracing::info!(
            event = agent_core::log::LogEvent::SerenaReminded.as_str(),
            task = %self.task,
            run = %self.run,
            step = number,
            searches,
            cli = self.cli.as_str(),
            "the run was told once to find code with Serena"
        );
        self.engine.history.serena_reminded(
            self.run,
            self.task,
            self.cli,
            searches,
            number,
            &self.engine.parts.clock,
        );
        self.engine
            .due_reminders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(DueReminder {
                task: self.task.clone(),
                run: self.run.clone(),
                cli: self.cli,
                searches,
            });
    }

    /// Feeds the lines written since the last call to the parser and its events to the history.
    async fn read_new(&mut self) -> Result<(), RunError> {
        let lines = self.tail.read_new().await?;
        self.feed(&lines).await
    }

    /// Reads what is left of the output after the process ended, the last line without a newline included.
    async fn drain(&mut self) -> Result<(), RunError> {
        // One look reads a bounded part: the end reads, part by part, all that was written when the process was over.
        let end = self.tail.len().await?;
        loop {
            let before = self.tail.offset();
            self.read_new().await?;
            if self.tail.offset() >= end || self.tail.offset() == before {
                break;
            }
        }
        if let Some(last) = self.tail.finish() {
            self.feed(&[last]).await?;
        }
        if self.tail.dropped() > 0 {
            tracing::warn!(
                event = agent_core::log::LogEvent::CliOutputUnreadable.as_str(),
                task = %self.task,
                run = %self.run,
                dropped = self.tail.dropped(),
                "lines of the output were too long or not text"
            );
        }
        Ok(())
    }

    /// Records that each call the stream showed and never ended did not end, as a step that names the step of the call.
    /// The run's end says it so that a reader of the log does not take the call for one still running.
    fn report_unfinished(&mut self) -> Result<(), RunError> {
        for call in self.parser.unfinished() {
            let Some(number) = self.calls.number_of(call) else {
                continue;
            };
            let at = Timestamp::now(&self.engine.parts.clock)?;
            self.steps = self.steps.saturating_add(1);
            self.engine.history.step(
                self.run,
                at,
                ActivityEvent::Info(format!("the call of step {number} never ended")),
            );
        }
        Ok(())
    }

    /// Gives `lines` to the parser and logs the events.
    async fn feed(&mut self, lines: &[String]) -> Result<(), RunError> {
        for line in lines {
            let events = match self.parser.push_line(line) {
                Ok(events) => events,
                Err(error) => {
                    self.unreadable.note(&error);
                    continue;
                }
            };
            if let Some(session) = self
                .parser
                .session()
                .filter(|session| Some(*session) != self.known_session.as_ref())
            {
                self.engine.history.session(self.run, session, &self.engine.parts.clock);
                self.known_session = Some(session.clone());
            }
            for event in events {
                if !matches!(event, ActivityEvent::Info(_) | ActivityEvent::Error(_)) {
                    self.progress = Progress::Made;
                }
                if matches!(
                    StepKind::of(&event),
                    StepKind::BusCall | StepKind::ToolCall | StepKind::Command | StepKind::FileEdit
                ) {
                    self.used_tool = true;
                }
                let at = Timestamp::now(&self.engine.parts.clock)?;
                self.steps = self.steps.saturating_add(1);
                let due = self.note_reminder(&event);
                let step_number = self.steps;
                let recorded = self.engine.history.step(self.run, at, event.clone());
                self.calls.returned(&event, recorded);
                self.loop_failures.feed(&event);
                if let Some(searches) = due {
                    self.log_reminder(step_number, searches);
                }
            }
            for end in self.parser.take_ends() {
                let Some(result) = self.calls.ended(&end) else {
                    continue;
                };
                let at = Timestamp::now(&self.engine.parts.clock)?;
                self.steps = self.steps.saturating_add(1);
                self.loop_failures.feed(&result);
                self.engine.history.step(self.run, at, result);
            }
            for unseen in self.parser.take_unseen_ends() {
                let at = Timestamp::now(&self.engine.parts.clock)?;
                self.steps = self.steps.saturating_add(1);
                let Some(number) = self.engine.history.step(self.run, at, unseen.call.clone()) else {
                    continue;
                };
                let Some(result) = call_steps::CallSteps::ended_unseen(&unseen.call, number, unseen.result) else {
                    continue;
                };
                self.steps = self.steps.saturating_add(1);
                self.loop_failures.feed(&result);
                self.engine.history.step(self.run, at, result);
            }
        }
        if !lines.is_empty() {
            self.keep_context().await;
        }
        Ok(())
    }

    /// Records in the history why the run was stopped for repeating one failing call, and logs the stop with its cause.
    fn record_repeated_failure_stop(&mut self, due: &Due) -> Result<(), RunError> {
        let at = Timestamp::now(&self.engine.parts.clock)?;
        self.steps = self.steps.saturating_add(1);
        self.engine.history.step(
            self.run,
            at,
            ActivityEvent::Info(format!(
                "stopped: the call \"{}\" failed {} times in a row",
                due.label, due.failures
            )),
        );
        tracing::warn!(
            event = agent_core::log::LogEvent::RunHung.as_str(),
            task = %self.task,
            run = %self.run,
            cause = "repeated_failure",
            label = %due.label,
            failures = due.failures,
            "a run repeated a failing call and was stopped by the watchdog"
        );
        Ok(())
    }

    /// Writes the context of the run's latest model call that told one to the context file of the task when it differs from what this
    /// run wrote last, so that the daemon can remind a session that nears the bound of its context while the run goes
    /// on. A stream that tells no context writes nothing. Best-effort: a refused write is logged with its cause and tried
    /// again at the next lines, and the run goes on; the reminder is only lost when no later write succeeds.
    async fn keep_context(&mut self) {
        let Some(context) = self.parser.latest_context() else {
            return;
        };
        if self.written_context == Some(context) {
            return;
        }
        let record = context::ContextRecord {
            run: self.run.clone(),
            session: self.known_session.clone(),
            context,
        };
        let dir = self.engine.parts.store.home().records_dir(self.task);
        let written = async {
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(|source| context::ContextError::Write {
                    path: dir.clone(),
                    source,
                })?;
            context::write_context(&dir, &record).await
        }
        .await;
        match written {
            Ok(()) => self.written_context = Some(context),
            Err(error) => tracing::warn!(
                event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                task = %self.task,
                run = %self.run,
                error = %error_chain(&error),
                "the context of a run was not written: its session is not reminded when it nears its bound"
            ),
        }
    }
}

/// The files of a run's directory that can hold the run's token: its raw output, its error output and its outcome. A token
/// printed on either stream reaches the file the run's output is copied from, so all three are cleaned.
pub(crate) fn token_bearing_files(run_dir: &Path) -> [PathBuf; 3] {
    [
        run_dir.join(launch::STDOUT_FILE),
        run_dir.join(launch::STDERR_FILE),
        run_dir.join(outcome::OUTCOME_FILE),
    ]
}
