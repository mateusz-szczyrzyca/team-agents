//! `agent guard-commit`: the `commit-msg` hook of an agent's runs asks whether the commit may be made.
//!
//! The commit is judged by the rule of the checks before a review, asked while it is only staged
//! ([`agent_core::decide::commit_guard`]): a commit that takes lines out of a test a `RED:` commit froze is made as a
//! `TEST-FIX:` commit of test files only, or not at all. In a worktree whose plan has `For:` lines every commit also
//! names a step of the plan in a `Step: N.M` trailer, with or without a `[checks]` table. The command reads and writes
//! nothing in the repository and asks no human. It judges a commit only in the worktree of a task of this home; the
//! frozen tests are judged for a repository with a `[checks]` table. Everywhere else the commit is allowed without a
//! word, and where it cannot judge (a home that does not load, git that fails) it says so and allows it: the checks
//! before the review look at the commit again.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{AbsolutePath, CommitGuard, RepoName};
use agent_core::decide::commit_guard::{
    StepRefusal, StepVerdict, Verdict, WorkerStepRefusal, judge_live_worker_steps, judge_step, judge_worker_steps,
};
use agent_core::decide::worker_steps::{self, WorkerSteps};
use agent_core::ids::{BranchName, InvalidId, RunId, TaskId};
use agent_core::plan::{PLAN_FILE, PlanError, parse_plan};
use agent_core::prompt::{GuardPrompt, HarnessPrompt, PromptError, Variables};
use agent_core::protocol::{Client, Command, Reply, WorkerRequestsRequest};
use agent_core::state::CommitId;
use agent_runtime::agentbus::{AgentBus, AgentBusError, DelegationStatus};
use agent_runtime::commit_guard::text::{RefusalTextError, refusal_text, step_refusal_text};
use agent_runtime::commit_guard::{CommitKind, GuardError, Judged, foreign_merge, judge_staged};
use agent_runtime::git::{CommitIdentity, Git, GitError, Revision, StagedAgainst};
use agent_runtime::harness_prompts::{HarnessPrompts, HarnessPromptsError};
use agent_runtime::process::error_chain;
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;
use agent_runtime::text_file::{TextFileError, read_text_file};
use tokio::io::AsyncWriteExt;

use super::gate::worktree_in;
use crate::client::{ClientError, Connection};
use crate::environment::{Environment, EnvironmentError};

/// The name of the identity git is run with here: no commit is made, but a handle has one.
const READER_NAME: &str = "team-agents";

/// The e-mail of that identity.
const READER_EMAIL: &str = "team-agents@team-agents.invalid";

/// What starts a line of the message that the editor shows and git's cleanup removes.
const COMMENT: char = '#';

/// The position, after the name of the command, of the parent in `/proc/<pid>/stat`: the state comes first.
const PARENT_FIELD: usize = 1;

/// The shortest abbreviation of `--amend` that no other option of `git commit` shares.
const SHORTEST_AMEND: &[u8] = b"--am";

/// The word that ends the options of a command line.
const END_OF_OPTIONS: &[u8] = b"--";

/// The short options of `git commit` that take a value: the message, a file with it, a commit to take it from, a template.
const SHORT_OPTIONS_WITH_VALUE: &[u8] = b"mFCct";

/// The long options of `git commit` that take their value as the next word.
const LONG_OPTIONS_WITH_VALUE: [&str; 12] = [
    "message",
    "file",
    "author",
    "date",
    "template",
    "reuse-message",
    "reedit-message",
    "fixup",
    "squash",
    "cleanup",
    "trailer",
    "pathspec-from-file",
];

/// The argument of `git commit` that replaces the last commit.
const AMEND: &[u8] = b"--amend";

/// Why `agent guard-commit` failed: the commit is refused, or the answer cannot be written.
#[derive(Debug, thiserror::Error)]
pub(crate) enum GuardCommitError {
    /// The commit is refused; the reasons were written.
    #[error("the commit is refused")]
    Refused,
    /// The answer cannot be written.
    #[error("cannot write the answer of the guard")]
    Output(#[source] io::Error),
}

/// The subject of the message `message`: its first line that is not blank and not a comment of the editor.
fn subject_of(message: &str) -> Option<&str> {
    message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with(COMMENT))
}

/// The parent of the process whose `/proc/<pid>/stat` is `stat`.
fn parent_of(stat: &str) -> Option<u32> {
    // The name of the command is in brackets and may hold brackets: the fields start after the last one.
    let (_, after_name) = stat.rsplit_once(')')?;
    after_name.split_whitespace().nth(PARENT_FIELD)?.parse().ok()
}

/// Whether the command line `cmdline` (arguments separated by NUL, as `/proc/<pid>/cmdline` holds it) asks `git commit`
/// to replace the last commit.
fn is_amend(cmdline: &[u8]) -> bool {
    let mut arguments = cmdline.split(|byte| *byte == 0);
    while let Some(argument) = arguments.next() {
        if argument == END_OF_OPTIONS {
            return false;
        }
        if is_amend_option(argument) {
            return true;
        }
        if takes_next_argument(argument) {
            // The next word is the value of the option, whatever it looks like.
            arguments.next();
        }
    }
    false
}

/// Whether `argument` is `--amend`, or an abbreviation of it that git accepts: the options of `git commit` that start
/// with `--am` are no other.
fn is_amend_option(argument: &[u8]) -> bool {
    argument.len() >= SHORTEST_AMEND.len() && AMEND.starts_with(argument)
}

/// Whether `argument` is an option of `git commit` whose value is the next word: a long option spelled out, or a cluster
/// of short options that ends with one that takes a value (`-m`, `-am`) and has nothing after it.
fn takes_next_argument(argument: &[u8]) -> bool {
    if let Some(long) = argument.strip_prefix(b"--") {
        return LONG_OPTIONS_WITH_VALUE.iter().any(|name| name.as_bytes() == long);
    }
    let Some(cluster) = argument.strip_prefix(b"-") else {
        return false;
    };
    // The first short option that takes a value takes the rest of the cluster; it takes the next word only when it is last.
    cluster
        .iter()
        .position(|letter| SHORT_OPTIONS_WITH_VALUE.contains(letter))
        .is_some_and(|position| position + 1 == cluster.len())
}

/// The most ancestors of this process that are looked at for `git commit --amend`: the hook is run by git, which is run
/// by the shell of the agent, a few steps below the CLI.
const MAX_ANCESTORS: usize = 8;

/// Why the commit cannot be judged.
#[derive(Debug, thiserror::Error)]
enum Unjudged {
    /// `AGENTS_HOME` or the directory of the process cannot be used.
    #[error(transparent)]
    Environment(#[from] EnvironmentError),
    /// The settings of the home cannot be read.
    #[error(transparent)]
    Settings(#[from] SettingsError),
    /// The worktree is of a repository that the configuration does not have.
    #[error("the configuration has no repository {repository}")]
    Repository {
        /// The repository the worktree belongs to.
        repository: RepoName,
    },
    /// The directory of the process is not text.
    #[error("the directory {path:?} is not text")]
    DirectoryNotText {
        /// The directory.
        path: std::path::PathBuf,
    },
    /// The directory of the process is no path git can be given.
    #[error("the directory {path:?} cannot be used")]
    Directory {
        /// The directory.
        path: std::path::PathBuf,
        /// Why not.
        #[source]
        source: agent_core::config::InvalidValue,
    },
    /// The file with the message of the commit cannot be read.
    #[error("cannot read the message {path:?}")]
    Message {
        /// The file git gave.
        path: std::path::PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The plan of the task cannot be read.
    #[error("cannot read the plan {path:?}")]
    PlanFile {
        /// The file.
        path: std::path::PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The plan of the task is not a plan.
    #[error("cannot parse plan {path:?}")]
    PlanText {
        /// The plan that could not be parsed.
        path: std::path::PathBuf,
        /// The parser failure, retained for diagnostics.
        #[source]
        source: PlanError,
    },
    /// The texts of the harness cannot be loaded.
    #[error(transparent)]
    Texts(#[from] HarnessPromptsError),
    /// Git or the checkout cannot be read.
    #[error(transparent)]
    Guard(#[from] GuardError),
    /// The staged paths cannot be read.
    #[error("cannot read staged paths for the worker-step guard")]
    Staged(#[source] GitError),
    /// The current requests cannot be read; the guard reports this and fails open.
    #[error("cannot read worker requests for the commit guard")]
    WorkerRequests(#[source] AgentBusError),
    /// The worker refusal text cannot be read.
    #[error("cannot read worker-step guard text {path:?}")]
    WorkerText {
        /// The refusal prompt that could not be read.
        path: std::path::PathBuf,
        /// The file read failure, retained for diagnostics.
        #[source]
        source: TextFileError,
    },
    /// The bounded worker plan read failed.
    #[error("cannot read worker-step plan {path:?}")]
    WorkerPlanFile {
        /// The plan that could not be read.
        path: std::path::PathBuf,
        /// The file read failure, retained for diagnostics.
        #[source]
        source: TextFileError,
    },
    /// The worker refusal template cannot be rendered.
    #[error("cannot render worker-step guard text")]
    WorkerRender(#[from] PromptError),
    /// The worker refusal file is missing.
    #[error("worker-step guard text {path:?} is missing")]
    WorkerTextMissing {
        /// The refusal prompt that is absent.
        path: std::path::PathBuf,
    },
    /// The text of the refusal cannot be made.
    #[error(transparent)]
    Refusal(#[from] RefusalTextError),
}

/// Whether a process above this one is `git commit --amend`: the commit then replaces the last one. A process that
/// cannot be read ends the search with no amend found, and the commit is judged as a new one, which is the stricter
/// reading.
async fn amend_requested() -> bool {
    let mut pid = std::process::id();
    for _ in 0..MAX_ANCESTORS {
        let stat = match tokio::fs::read_to_string(format!("/proc/{pid}/stat")).await {
            Ok(stat) => stat,
            Err(error) => {
                tracing::debug!(%error, pid, "a process of the ancestry cannot be read");
                return false;
            }
        };
        let Some(parent) = parent_of(&stat).filter(|parent| *parent > 1) else {
            return false;
        };
        match tokio::fs::read(format!("/proc/{parent}/cmdline")).await {
            Ok(cmdline) if is_amend(&cmdline) => return true,
            Ok(_) => {}
            Err(error) => {
                tracing::debug!(%error, pid = parent, "a process of the ancestry cannot be read");
                return false;
            }
        }
        pid = parent;
    }
    false
}

/// Why the commit with `message` is refused for its `Step:` trailer, if it is: in a worktree whose plan has `For:`
/// lines, every commit names a step of the plan, also one that a cherry-pick, a revert or a rebase makes.
async fn step_refusal(directory: &Path, message: &str) -> Result<Option<StepRefusal>, Unjudged> {
    let path = directory.join(PLAN_FILE);
    let text = match tokio::fs::read_to_string(&path).await {
        Ok(text) => text,
        // A worktree with no plan (a reviewer's, a worker's) has no step to name.
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(Unjudged::PlanFile { path, source }),
    };
    let plan = parse_plan(&text).map_err(|source| Unjudged::PlanText { path, source })?;
    if !plan.ties_requirements() {
        return Ok(None);
    }
    Ok(match judge_step(&plan, message) {
        StepVerdict::Allowed => None,
        StepVerdict::Refused(refusal) => Some(refusal),
    })
}

/// What a participant is told about a merge in progress that brings in a commit no part of `origin/<base>`: the
/// commit the merge brings in, the base that may be merged instead, and the command that undoes the merge.
///
/// # Errors
/// [`RefusalTextError::Variable`] when a value does not fit the text's variable;
/// [`RefusalTextError::Render`] when the text of the catalog cannot be rendered.
fn foreign_merge_text(
    texts: &HarnessPrompts,
    merged: &CommitId,
    base: &BranchName,
) -> Result<String, RefusalTextError> {
    let values = Variables::new()
        .with("merged", merged.as_str())
        .and_then(|values| values.with("base", base.as_str()))
        .map_err(RefusalTextError::Variable)?;
    texts
        .render(HarnessPrompt::ForeignMerge, &values)
        .map_err(RefusalTextError::Render)
}

/// What a participant is told when the refusal of its foreign merge could not be left in the log of its run: the
/// refusal stands, and `error` says why the note is missing.
///
/// # Errors
/// [`RefusalTextError::Variable`] when the error does not fit the text's variable;
/// [`RefusalTextError::Render`] when the text of the catalog cannot be rendered.
fn unnoted_merge_text(texts: &HarnessPrompts, error: &RefusalNoteError) -> Result<String, RefusalTextError> {
    let values = Variables::new()
        .with("error", error_chain(error))
        .map_err(RefusalTextError::Variable)?;
    texts
        .render(HarnessPrompt::ForeignMergeUnnoted, &values)
        .map_err(RefusalTextError::Render)
}

/// Why the refusal of a foreign merge could not be left in the run directory of the run that made it.
#[derive(Debug, thiserror::Error)]
enum RefusalNoteError {
    /// A worker-file refusal could not be encoded for its log note.
    #[error("cannot encode worker-step refusal")]
    Json(#[source] serde_json::Error),
    /// The directory does not resolve to a run directory of this home's `task`: no such run, or no run of the task.
    #[error("{path:?} is no run directory of {task}")]
    NotRunDirectory {
        /// The directory the hook named, as it was given.
        path: PathBuf,
        /// The task whose run directory it should be, as text.
        task: String,
    },
    /// The directory or the run directory of the task cannot be read from the filesystem.
    #[error("cannot read {path:?}")]
    Resolve {
        /// The directory that could not be read.
        path: PathBuf,
        /// The OS failure: kept as the cause, not repeated in the message.
        source: io::Error,
    },
    /// The last part of the directory is not an ID of a run of this home.
    #[error("{name:?} is no run ID of {task}")]
    BadRun {
        /// The name found where the run ID should be.
        name: String,
        /// The task whose run IDs it should be, as text.
        task: String,
        /// Why the name is no run ID: kept as the cause, not repeated in the message.
        source: InvalidId,
    },
    /// The note file of the run could not be written.
    #[error("cannot write {path:?}")]
    Append {
        /// The note file that could not be written.
        path: PathBuf,
        /// The OS failure: kept as the cause, not repeated in the message.
        source: io::Error,
    },
}

/// The run whose directory `given` is, when it is the run directory of a run of `task` in `home`. Both paths are
/// resolved first, so the directory a hook's `$0` saw still matches a home reached through a symlink. The hook of a
/// run is this agent's own process, but a directory the command is told travels where no hook sends it, so it only
/// counts when it names this home's run of this task.
///
/// # Errors
/// [`RefusalNoteError::NotRunDirectory`], [`RefusalNoteError::Resolve`] or [`RefusalNoteError::BadRun`] when it
/// does not name one.
async fn run_of(home: &Home, task: &TaskId, given: &Path) -> Result<RunId, RefusalNoteError> {
    let not_run = |task: String| RefusalNoteError::NotRunDirectory {
        path: given.to_path_buf(),
        task,
    };
    let named = tokio::fs::canonicalize(given)
        .await
        .map_err(|source| RefusalNoteError::Resolve {
            path: given.to_path_buf(),
            source,
        })?;
    let Some(name) = named.file_name().and_then(|name| name.to_str()) else {
        return Err(not_run(task.as_str().to_owned()));
    };
    let run = RunId::from_str(name).map_err(|source| RefusalNoteError::BadRun {
        name: name.to_owned(),
        task: task.as_str().to_owned(),
        source,
    })?;
    let directory = home.run_dir(task, &run);
    let own = tokio::fs::canonicalize(&directory)
        .await
        .map_err(|source| RefusalNoteError::Resolve {
            path: directory,
            source,
        })?;
    if own == named {
        return Ok(run);
    }
    Err(not_run(task.as_str().to_owned()))
}

/// Leaves the refusal of a foreign merge in the run directory the hook of its run named: one appended line
/// `<merged> <base>`, read back when the run's process ends for its `commit_refused_foreign_merge` event. Without
/// a directory there is no run to note the refusal in — a direct call of the command, or the hook of a run started
/// by an older daemon — and the refusal stands without a note: the checks before the review look at the push again.
///
/// # Errors
/// [`RefusalNoteError`] when the directory names no run of `task`, or the line cannot be appended.
async fn note_foreign_merge(
    home: &Home,
    task: &TaskId,
    run_dir: Option<&Path>,
    merged: &CommitId,
    base: &BranchName,
) -> Result<(), RefusalNoteError> {
    let Some(run_dir) = run_dir else {
        return Ok(());
    };
    let run = run_of(home, task, run_dir).await?;
    let path = home.commit_refused_foreign_merge_file(task, &run);
    let line = format!("{} {}\n", merged.as_str(), base.as_str());
    let mut note = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
        .map_err(|source| RefusalNoteError::Append {
            path: path.clone(),
            source,
        })?;
    note.write_all(line.as_bytes())
        .await
        .map_err(|source| RefusalNoteError::Append {
            path: path.clone(),
            source,
        })?;
    note.flush()
        .await
        .map_err(|source| RefusalNoteError::Append { path, source })
}

/// Maximum bytes read from a plan, assignment record or guard text.
const WORKER_GUARD_BYTES: usize = 1 << 20;

/// The task and configured bus observed by a holder's worker-file guard.
struct WorkerGuard<'a> {
    /// Isolated installation holding the record.
    home: &'a Home,
    /// Directory of the prompt files used to render worker-step refusals.
    prompts_dir: &'a Path,
    /// Holder whose requests are queried.
    task: &'a TaskId,
    /// Configured bus CLI; no process starts before a path conflict is found.
    bus: &'a AgentBus,
}

/// Reads the assignment record; missing or damaged records disable only this check.
async fn worker_record(home: &Home, task: &TaskId) -> Option<WorkerSteps> {
    let path = home.task_dir(task).join("worker-steps.json");
    match read_text_file(&path, WORKER_GUARD_BYTES).await {
        Ok(Some(file)) => match serde_json::from_str::<WorkerSteps>(&file.text) {
            Ok(record) => Some(record),
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "cannot judge worker files from the record");
                None
            }
        },
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "cannot read the worker-step record");
            None
        }
    }
}

/// Why the commit guard could not ask the daemon for the requests for workers of its task.
#[derive(Debug, thiserror::Error)]
enum GuardAskError {
    /// The daemon could not be asked at all: no conversation with it.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// The daemon answered with something else than the requests for workers.
    #[error("the daemon answered with {kind}, not with the requests for workers")]
    UnexpectedKind {
        /// What it answered as.
        kind: &'static str,
    },
}

/// The requests for workers that the daemon answers; the daemon can read the bus where a sandboxed run cannot.
///
/// # Errors
/// [`GuardAskError`] when the daemon cannot be asked or answers something else. The caller falls back to the bus on
/// any of it: the daemon may be too old for the command, or none may be running.
async fn daemon_worker_requests(home: &Home, task: &TaskId) -> Result<Vec<worker_steps::TaskRequest>, GuardAskError> {
    let mut connection = Connection::connect(&home.socket_file()).await?;
    // Bounded by the client's request timeout: the owner answers the request at once, so a daemon that accepts and
    // then never answers is treated like one that cannot be reached, and the guard falls back to the bus.
    let reply = connection
        .request(
            Client::Cli,
            Command::WorkerRequests(WorkerRequestsRequest { task: task.clone() }),
        )
        .await?;
    let Reply::WorkerRequests { requests } = reply else {
        return Err(GuardAskError::UnexpectedKind {
            kind: super::status::kind_of(&reply),
        });
    };
    Ok(requests)
}

/// Reads the index and consults the bus only for a candidate Out-file conflict.
async fn worker_refusal(
    guard: WorkerGuard<'_>,
    directory: &Path,
    git: &Git,
    kind: CommitKind,
) -> Result<Option<WorkerStepRefusal>, Unjudged> {
    let WorkerGuard {
        home,
        prompts_dir: _,
        task,
        bus,
    } = guard;
    let Some(record) = worker_record(home, task).await else {
        return Ok(None);
    };
    let plan_path = directory.join(PLAN_FILE);
    let Some(file) =
        read_text_file(&plan_path, WORKER_GUARD_BYTES)
            .await
            .map_err(|source| Unjudged::WorkerPlanFile {
                path: plan_path,
                source,
            })?
    else {
        return Ok(None);
    };
    let plan = parse_plan(&file.text).map_err(|source| Unjudged::PlanText {
        path: directory.join(PLAN_FILE),
        source,
    })?;
    let head = git.rev_parse(&Revision::Head).await.map_err(Unjudged::Staged)?;
    let parent = match kind {
        CommitKind::New => Some(head),
        CommitKind::Amend => git
            .resolve_commit(&format!("{head}^"))
            .await
            .map_err(Unjudged::Staged)?,
    };
    let against = match parent {
        Some(parent) => StagedAgainst::Commit(parent),
        None => StagedAgainst::EmptyTree,
    };
    let staged = git.staged_changes(&against).await.map_err(Unjudged::Staged)?;
    let paths = staged.into_iter().map(|file| file.path).collect::<Vec<_>>();
    if judge_worker_steps(&plan, Some(&record), &paths).is_none() {
        return Ok(None);
    }
    let requests: Vec<worker_steps::TaskRequest> = match daemon_worker_requests(home, task).await {
        Ok(requests) => requests,
        Err(not_asked) => {
            // The daemon cannot be asked: none is running, it is too old for the command, or it answers nothing this
            // token may read. The bus is read the way the guard always has; when it fails too, the warning says so.
            tracing::debug!(
                task = %task,
                reason = %error_chain(&not_asked),
                "the commit guard reads the worker requests from the bus: the daemon did not answer"
            );
            bus.helper_dump(task)
                .await
                .map_err(Unjudged::WorkerRequests)?
                .iter()
                .map(worker_request_fact)
                .collect()
        }
    };
    Ok(judge_live_worker_steps(&plan, Some(&record), &paths, &requests))
}

/// Converts bus request states without putting runtime types in the pure decision.
fn worker_request_fact(request: &agent_runtime::agentbus::TaskRequest) -> worker_steps::TaskRequest {
    worker_steps::TaskRequest {
        id: worker_steps::RequestId(request.id.number()),
        step: request.step,
        status: match request.status {
            DelegationStatus::Queued => worker_steps::RequestStatus::Queued,
            DelegationStatus::Starting => worker_steps::RequestStatus::Starting,
            DelegationStatus::Running => worker_steps::RequestStatus::Running,
            DelegationStatus::Done => worker_steps::RequestStatus::Done,
            DelegationStatus::Failed => worker_steps::RequestStatus::Failed,
            DelegationStatus::Unclear => worker_steps::RequestStatus::Unclear,
        },
    }
}

/// Renders the catalog's worker-file refusal with the exact staged path.
async fn worker_refusal_text(prompts_dir: &Path, refusal: &WorkerStepRefusal) -> Result<String, Unjudged> {
    let spec = GuardPrompt::WorkerStepOut.spec();
    let path = prompts_dir.join(spec.path());
    let file = read_text_file(&path, WORKER_GUARD_BYTES)
        .await
        .map_err(|source| Unjudged::WorkerText {
            path: path.clone(),
            source,
        })?
        .ok_or(Unjudged::WorkerTextMissing { path })?;
    let values = Variables::new()
        .with("step", refusal.step.to_string())
        .and_then(|values| values.with("request", format!("H{}", refusal.request.0)))
        .and_then(|values| values.with("path", refusal.path.as_str()))
        .map_err(RefusalTextError::Variable)?;
    Ok(spec.render(&file.text, &values)?)
}

/// Appends a JSON refusal note for the run engine to log after the hook exits.
async fn note_worker_refusal(
    home: &Home,
    task: &TaskId,
    run_dir: Option<&Path>,
    refusal: &WorkerStepRefusal,
) -> Result<(), RefusalNoteError> {
    let Some(run_dir) = run_dir else {
        return Ok(());
    };
    let run = run_of(home, task, run_dir).await?;
    let path = home.run_dir(task, &run).join("commit-refused-worker-step.jsonl");
    let mut line = serde_json::to_vec(refusal).map_err(RefusalNoteError::Json)?;
    line.push(b'\n');
    let mut note = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
        .map_err(|source| RefusalNoteError::Append {
            path: path.clone(),
            source,
        })?;
    note.write_all(&line).await.map_err(|source| RefusalNoteError::Append {
        path: path.clone(),
        source,
    })?;
    note.flush()
        .await
        .map_err(|source| RefusalNoteError::Append { path, source })
}

/// Loads and renders worker protection as one independently fallible check.
async fn checked_worker_refusal(
    guard: WorkerGuard<'_>,
    directory: &Path,
    git: &Git,
    kind: CommitKind,
) -> Result<Option<(WorkerStepRefusal, String)>, Unjudged> {
    let prompts_dir = guard.prompts_dir;
    let Some(refusal) = worker_refusal(guard, directory, git, kind).await? else {
        return Ok(None);
    };
    let text = worker_refusal_text(prompts_dir, &refusal).await?;
    Ok(Some((refusal, text)))
}

/// Opens the read-only Git handle used by the independent commit checks.
fn guard_git(directory: &Path) -> Result<Git, Unjudged> {
    let invalid = |source| Unjudged::Directory {
        path: directory.to_path_buf(),
        source,
    };
    let text = directory.to_str().ok_or_else(|| Unjudged::DirectoryNotText {
        path: directory.to_path_buf(),
    })?;
    // Nothing is committed through this handle: it only reads, and a handle has an identity.
    Ok(Git::new(
        AbsolutePath::from_str(text).map_err(invalid)?,
        CommitIdentity::new(READER_NAME.to_owned(), READER_EMAIL.to_owned(), None),
    ))
}

/// The result of independent commit checks, including a worker-only failure.
#[derive(Debug)]
enum Judgment {
    /// No check refuses or needs a warning.
    Allowed,
    /// The worker or the step check failed open while all other checks allowed the commit.
    Warning(String),
    /// At least one check refused; the text also includes any worker or step warning.
    Refused(String),
}

/// The text that tells why the commit may not be made, or nothing when it may.
async fn judge(environment: &Environment, message_file: &Path, run_dir: Option<&Path>) -> Result<Judgment, Unjudged> {
    let home = environment.home()?;
    let prompts_dir = environment.prompts_dir(&home, None)?;
    let directory = environment.directory()?;
    let Some((repository, task)) = worktree_in(&home, directory).await else {
        return Ok(Judgment::Allowed);
    };
    let config = Settings::load_config(&home).await?;
    let Some(repo) = config.repo(&repository) else {
        return Err(Unjudged::Repository { repository });
    };
    if repo.commit_guard != CommitGuard::Enabled {
        return Ok(Judgment::Allowed);
    }
    let message = tokio::fs::read_to_string(message_file)
        .await
        .map_err(|source| Unjudged::Message {
            path: message_file.to_path_buf(),
            source,
        })?;
    let Some(subject) = subject_of(&message) else {
        return Ok(Judgment::Allowed);
    };
    let kind = if amend_requested().await {
        CommitKind::Amend
    } else {
        CommitKind::New
    };
    let git = guard_git(directory)?;
    // A plan the guard cannot read or parse leaves only the steps unjudged: the frozen tests and the merges do not
    // depend on it, so one bad line of the agent's plan does not switch the whole guard off (#965).
    let (step, step_warning) = match step_refusal(directory, &message).await {
        Ok(step) => (step, None),
        Err(error) => (None, Some(step_warning(&error))),
    };
    let bus = AgentBus::new(config.binaries().agentbus.clone(), home.absolute_root().clone());
    let worker_result = checked_worker_refusal(
        WorkerGuard {
            home: &home,
            prompts_dir: &prompts_dir,
            task: &task,
            bus: &bus,
        },
        directory,
        &git,
        kind,
    )
    .await;
    // Worker I/O cannot cancel a refusal from another independent check.
    let (worker, worker_warning) = match worker_result {
        Ok(worker) => (worker, None),
        Err(error) => (None, Some(worker_warning(&error))),
    };
    let (frozen, foreign) = if let Some(rules) = repo.checks.as_ref() {
        match judge_staged(&git, rules, &repo.base_branch, subject, kind, environment.publication()).await? {
            Judged::NotAuthored(_) | Judged::Verdict(Verdict::Allowed) => (None, None),
            Judged::Verdict(Verdict::Refused(refusals)) => (Some(refusals), None),
            Judged::ForeignMerge { merged } => (None, Some(merged)),
        }
    } else {
        // Without the table no test file is known, but a merge of another item's work is refused all the same.
        (
            None,
            foreign_merge(&git, &repo.base_branch, environment.publication()).await?,
        )
    };
    let mut told: Vec<String> = [step_warning, worker_warning].into_iter().flatten().collect();
    if step.is_none() && worker.is_none() && frozen.is_none() && foreign.is_none() {
        return Ok(if told.is_empty() {
            Judgment::Allowed
        } else {
            Judgment::Warning(told.join("\n"))
        });
    }
    let texts = HarnessPrompts::load(&prompts_dir, config.language()).await?;
    if let Some(merged) = foreign.as_ref() {
        told.push(foreign_merge_text(&texts, merged, &repo.base_branch)?);
        if let Err(error) = note_foreign_merge(&home, &task, run_dir, merged, &repo.base_branch).await {
            // The refusal stands; only the run's log goes without it, so the agent is told in the same text.
            told.push(unnoted_merge_text(&texts, &error)?);
        }
    }
    if let Some((refusal, text)) = worker {
        told.push(text);
        if let Err(error) = note_worker_refusal(&home, &task, run_dir, &refusal).await {
            // Refusal still protects the file; tell the holder why its log note is missing.
            told.push(unnoted_merge_text(&texts, &error)?);
        }
    }
    if let Some(refusals) = frozen {
        told.push(refusal_text(&texts, &refusals)?);
    }
    if let Some(refusal) = step {
        told.push(step_refusal_text(&texts, &refusal)?);
    }
    Ok(Judgment::Refused(told.join("\n")))
}

/// Reports a plan the step check could not read or parse while retaining the other checks' decisions.
fn step_warning(error: &Unjudged) -> String {
    format!(
        "agent guard-commit: the steps of this commit were not judged ({}); other commit checks still apply",
        error_chain(error)
    )
}

/// Reports the worker-only failure while retaining the other checks' decisions.
fn worker_warning(error: &Unjudged) -> String {
    format!(
        "agent guard-commit: worker files were not judged ({}); other commit checks still apply",
        error_chain(error)
    )
}

/// Asks whether the commit whose message is in `message_file` may be made, in the directory of `environment`.
/// `run_dir` is the directory of the run whose `commit-msg` hook asks, where a refused merge leaves its note for the
/// daemon's log at the run's end; `None` when there is none to note it in.
///
/// # Errors
/// [`GuardCommitError::Refused`] when it may not, after the reasons are written to `out`;
/// [`GuardCommitError::Output`] when `out` refuses the text.
pub(crate) async fn guard_commit(
    environment: &Environment,
    run_dir: Option<&Path>,
    message_file: &Path,
    out: &mut impl Write,
) -> Result<(), GuardCommitError> {
    match judge(environment, message_file, run_dir).await {
        Ok(Judgment::Allowed) => Ok(()),
        Ok(Judgment::Warning(text)) => writeln!(out, "{text}").map_err(GuardCommitError::Output),
        Ok(Judgment::Refused(text)) => {
            writeln!(out, "{text}").map_err(GuardCommitError::Output)?;
            Err(GuardCommitError::Refused)
        }
        // A guard that cannot judge says so and lets the commit be made: the checks before the review look at it again.
        Err(reason) => writeln!(
            out,
            "agent guard-commit: this commit was not judged ({}); it is made, and the checks before the review will look at it",
            error_chain(&reason)
        )
        .map_err(GuardCommitError::Output),
    }
}

#[cfg(test)]
mod tests;
