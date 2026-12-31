//! Sandboxed model execution for `agent supervise`: prepares the working directory, builds full Landlock rules, invokes the configured CLI through `agent sandbox-exec`, and enforces `run_minutes`.
use crate::daemon::owner::start::new_session_id;
use crate::environment::{ROOM_TURN_FROM_STDIN_VARIABLE, ROOM_TURN_VARIABLE, SUPERVISOR_DIR_VARIABLE};
use agent_core::cli::{BuildRunError, RunMode, RunRequest};
use agent_core::config::{AbsolutePath, CliArgs, EnvName, InvalidValue, ModelName, Program, SupervisorName};
use agent_core::ids::{GenerateIdError, RunId, TaskId};
use agent_core::kinds::CliKind;
use agent_core::prompt::{PromptError, SupervisorPrompt, Variables, VariablesError};
use agent_core::sandbox::{
    SandboxRules, cli_fixed_state, cli_granted_paths, missing_cli_state, overlaps_any, supervisor_rules,
};
use agent_core::supervise::WakeEvent;
use agent_runtime::cgroup::{CgroupTree, CreateRunError, FinishRunError, RunCgroup};
use agent_runtime::cli::adapter_for;
use agent_runtime::clock::SystemClock;
use rand::SeedableRng;
use rand::rngs::{StdRng, SysError, SysRng};
use rustix::fs::OFlags;
use rustix::process::Pid;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
mod room_context;
/// Directories that a supervisor's model run works in and links into its working directory.
#[derive(Debug, Clone)]
pub(crate) struct RunLayout {
    /// Working directory inside the state volume (holds `notes.md`, `decisions.md`, `wake.md` and links).
    pub(crate) work_dir: PathBuf,
    /// Directory of the repository's skills (`skills/`), linked as `skills/`, `.claude/skills/` and `.agents/skills/`.
    pub(crate) skills_dir: PathBuf,
    /// Directory of the human's supervision documents (`AGENTS_HOME/supervision/documents/`), linked as `documents/`.
    pub(crate) documents_dir: PathBuf,
    /// Files of `documents_dir` named by `[supervisors.NAME] documents`.
    pub(crate) supervisor_documents: Vec<agent_core::repo_path::RepoPath>,
    /// Repository documents named by `[repo] supervisor_documents`, read from each repository's clone.
    pub(crate) project_documents: Vec<super::documents::ProjectDocuments>,
}
/// Configuration for one sandboxed supervisor model runner.
#[derive(Debug, Clone)]
pub(crate) struct SandboxedRunConfig {
    /// Name of the supervisor, substituted into `prompts/supervisor/wake.md`.
    pub(crate) name: SupervisorName,
    /// CLI kind configured under `[supervisors.NAME]`.
    pub(crate) cli: CliKind,
    /// Executable program for `cli`, from `[binaries]`.
    pub(crate) program: Program,
    /// Optional model name from `[supervisors.NAME]`.
    pub(crate) model: Option<ModelName>,
    /// Extra CLI arguments from `[supervisors.NAME]`.
    pub(crate) extra_args: CliArgs,
    /// Optional model context window in tokens.
    pub(crate) context: Option<u64>,
    /// Optional max output tokens.
    pub(crate) output: Option<u64>,
    /// Account environment variables from `[accounts.NAME]`, if configured.
    pub(crate) account_env: BTreeMap<EnvName, String>,
    /// Working directory and symlink targets for the run.
    pub(crate) layout: RunLayout,
    /// The installation's `AGENTS_HOME`, whose secrets and other entries must stay outside the grants.
    pub(crate) agents_home: PathBuf,
    /// Directory of this supervisor's token (`AGENTS_HOME/supervisors/NAME`), passed as `AGENT_SUPERVISOR_DIR`.
    pub(crate) supervisor_dir: PathBuf,
    /// Directory holding prompt templates (`prompts/`).
    pub(crate) prompts_dir: PathBuf,
    /// Read-only mounts granted to the sandboxed run.
    pub(crate) readable_mounts: Vec<PathBuf>,
    /// Unix socket paths or directories the sandboxed run may connect to.
    pub(crate) connectable_sockets: Vec<PathBuf>,
    /// Path to the `agent` executable used to invoke `agent sandbox-exec`.
    pub(crate) agent_bin: PathBuf,
    /// Maximum duration of one model run (`run_minutes`).
    pub(crate) run_timeout: Duration,
}
/// Runs a supervisor's configured CLI inside `agent sandbox-exec` with full Landlock rules.
#[derive(Debug, Clone)]
pub(crate) struct SandboxedModelRun {
    /// Immutable configuration for every model run of this supervisor.
    config: SandboxedRunConfig,
    /// Per-run cgroup tree; `None` runs without a cgroup.
    cgroup_tree: Option<Arc<CgroupTree>>,
}
impl SandboxedModelRun {
    /// Creates a sandboxed runner from `config`.
    #[must_use]
    pub(crate) const fn new(config: SandboxedRunConfig) -> Self {
        Self {
            config,
            cgroup_tree: None,
        }
    }
    /// Sets the cgroup tree used for the runs; `None` runs without one.
    #[must_use]
    pub(crate) fn with_cgroup_tree(mut self, tree: Option<Arc<CgroupTree>>) -> Self {
        self.cgroup_tree = tree;
        self
    }
    /// Creates this run's cgroup when a tree is configured.
    async fn create_cgroup(&self, rng: &mut StdRng) -> Result<Option<RunCgroup>, ModelError> {
        let Some(tree) = &self.cgroup_tree else {
            return Ok(None);
        };
        let task = TaskId::generate(&SystemClock, rng).map_err(ModelError::GenerateId)?;
        let run = RunId::generate(&SystemClock, rng).map_err(ModelError::GenerateId)?;
        let tree = Arc::clone(tree);
        let run = tokio::task::spawn_blocking(move || tree.create_run(&task, &run))
            .await
            .map_err(ModelError::CgroupTask)?
            .map_err(ModelError::CgroupCreate)?;
        Ok(Some(run))
    }
    /// Executes one sandboxed model run for `events`.
    pub(crate) async fn run_once(&self, events: &[WakeEvent]) -> Result<(), ModelError> {
        self.run_once_with_room(events, None).await
    }
    /// Refreshes an assigned part before launching and acknowledges its actual start.
    pub(crate) async fn run_once_with_room(
        &self,
        events: &[WakeEvent],
        room: Option<&super::socket::RoomTurnSession>,
    ) -> Result<(), ModelError> {
        let (assignment, retained) = room_assignment(room, events).await;
        let events = retained.as_slice();
        if events.is_empty() {
            return Ok(());
        }
        let cfg = &self.config;
        let (_wake_path, documents) = match assignment.as_ref() {
            Some(part) => prepare_work_dir_with_room(&cfg.layout, events, Some(part)),
            None => prepare_work_dir_staged(&cfg.layout, events),
        }?;
        let run_dir = prepare_run_directory(cfg)?;
        let mut rng = StdRng::try_from_rng(&mut SysRng).map_err(ModelError::Random)?;
        let request = RunRequest {
            program: cfg.program.clone(),
            model: cfg.model.clone(),
            extra_args: cfg.extra_args.clone(),
            mode: RunMode::New {
                session_id: new_session_id(&mut rng).map_err(ModelError::SessionId)?,
            },
            prompt: render_wake_prompt(&cfg.prompts_dir, &cfg.name, events)?,
            working_dir: to_abs(&cfg.layout.work_dir)?,
            run_dir: to_abs(&run_dir)?,
            mcp_servers: BTreeMap::new(),
            context: cfg.context,
            output: cfg.output,
        };
        let spec = adapter_for(cfg.cli).build_run(&request).map_err(ModelError::BuildRun)?;
        let rules_path = run_dir.join("sandbox-rules.json");
        write_sandbox_rules(cfg, &run_dir, &rules_path)?;
        for file in &spec.files {
            if let Some(p) = file.path.as_path().parent() {
                ensure_real_dir(p, "create run file dir")?;
            }
            write_regular_file(file.path.as_path(), &file.content, "write run file")?;
        }
        let mut guard = RunGuard {
            cgroup: self.create_cgroup(&mut rng).await?,
            group: None,
        };
        let temp_dir = cfg.layout.work_dir.join("tmp");
        let mut command = Command::new(&cfg.agent_bin);
        command.arg("sandbox-exec");
        if let Some(dir) = guard.cgroup.as_ref().map(RunCgroup::path) {
            command.arg("--cgroup").arg(dir);
        }
        command
            .args(["--rules"])
            .arg(&rules_path)
            .arg("--")
            .arg(spec.program.as_path())
            .args(&spec.args)
            .current_dir(&cfg.layout.work_dir)
            .env(SUPERVISOR_DIR_VARIABLE, &cfg.supervisor_dir)
            .env("TMPDIR", &temp_dir)
            .env("TMP", &temp_dir)
            .env("TEMP", &temp_dir)
            .envs(cfg.account_env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env_remove(ROOM_TURN_VARIABLE)
            .env_remove(ROOM_TURN_FROM_STDIN_VARIABLE)
            .env("HOME", cli_home(cfg))
            .process_group(0)
            .kill_on_drop(true);
        if assignment.is_some() {
            command.env(ROOM_TURN_FROM_STDIN_VARIABLE, "1").stdin(Stdio::piped());
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(source) => {
                if let Err(cleanup) = guard.finish().await {
                    tracing::warn!(error = %cleanup, "cannot clean up supervisor model cgroup after spawn failure");
                }
                return Err(ModelError::Io("spawn sandbox-exec", cfg.agent_bin.clone(), source));
            }
        };
        guard.group = child.id().and_then(|id| i32::try_from(id).ok()).and_then(Pid::from_raw);
        let (acknowledged, waited) = tokio::join!(
            acknowledge_room(room, assignment.as_ref(), child.stdin.take()),
            tokio::time::timeout(cfg.run_timeout, child.wait())
        );
        let outcome = match waited {
            Ok(result) => result
                .map_err(|s| ModelError::Io("wait for model", cfg.agent_bin.clone(), s))
                .and_then(|status| status.success().then_some(()).ok_or(ModelError::Exited(status))),
            Err(_elapsed) => return Err(stop_timed_out(&mut child, guard, cfg.run_timeout).await),
        };
        match (outcome, guard.finish().await) {
            (Err(original), Err(cleanup)) => {
                tracing::warn!(error = %cleanup, "cannot finish supervisor model cgroup after a failed run");
                Err(original)
            }
            (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => {
                acknowledged?;
                documents.save_state()?;
                Ok(())
            }
        }
    }
}
/// Creates the private run directory, refusing an existing non-directory entry.
fn prepare_run_directory(cfg: &SandboxedRunConfig) -> Result<PathBuf, ModelError> {
    let run_dir = cli_home(cfg).join(".run");
    match fs::symlink_metadata(&run_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => return Err(ModelError::RunDirNotDirectory(run_dir)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(ModelError::Io("inspect run dir", run_dir, err)),
    }
    fs::create_dir_all(&run_dir).map_err(|s| ModelError::Io("create run dir", run_dir.clone(), s))?;
    Ok(run_dir)
}
/// Refreshes the assignment immediately before preparing its carrying run.
async fn room_assignment(
    room: Option<&super::socket::RoomTurnSession>,
    events: &[WakeEvent],
) -> (Option<agent_core::protocol::RoomTurnAssignment>, Vec<WakeEvent>) {
    let assignment = match room.filter(|_| events.contains(&WakeEvent::Room)) {
        Some(session) => match session.assignment(super::socket::RoomPollMode::Context).await {
            Ok(assignment) => assignment,
            Err(error) => {
                tracing::warn!(error = %error, "cannot obtain room context; keeping other supervisor events");
                None
            }
        },
        None => None,
    };
    let retained = events
        .iter()
        .filter(|&event| *event != WakeEvent::Room || assignment.is_some() || room.is_none())
        .cloned()
        .collect();
    (assignment, retained)
}
/// Records the carrying run's launch without delaying its process timeout.
async fn acknowledge_room(
    room: Option<&super::socket::RoomTurnSession>,
    assignment: Option<&agent_core::protocol::RoomTurnAssignment>,
    handover: Option<tokio::process::ChildStdin>,
) -> Result<(), ModelError> {
    if let (Some(session), Some(assignment)) = (room, assignment) {
        let started = agent_core::state::Timestamp::now(&SystemClock).map_err(ModelError::Clock)?;
        if let super::socket::RoomLaunch::Started(Some(credential)) = session
            .launch(assignment.first.clone(), started)
            .await
            .map_err(ModelError::RoomLink)?
        {
            let mut handover = handover.ok_or_else(|| {
                ModelError::RoomHandover(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "room handover pipe is missing",
                ))
            })?;
            handover
                .write_all(credential.expose().as_bytes())
                .await
                .map_err(ModelError::RoomHandover)?;
        }
    }
    Ok(())
}
/// Kills the timed-out run's process group and cgroup before reaping the child and returning [`ModelError::TimedOut`].
async fn stop_timed_out(child: &mut tokio::process::Child, guard: RunGuard, limit: Duration) -> ModelError {
    let finished = guard.finish().await;
    if let Err(e) = child.start_kill() {
        tracing::warn!(error = %e, "cannot kill timed-out supervisor model process");
    }
    if let Err(e) = child.wait().await {
        tracing::warn!(error = %e, "cannot reap timed-out supervisor model process");
    }
    if let Err(cleanup) = finished {
        tracing::warn!(error = %cleanup, "cannot finish supervisor model cgroup after a timed-out run");
    }
    ModelError::TimedOut { limit }
}
/// Owns one run's cgroup and process group, killing descendants on completion, timeout or cancellation.
struct RunGuard {
    /// Cgroup of the run, when a cgroup tree is configured.
    cgroup: Option<RunCgroup>,
    /// Process group of the started CLI, when it was spawned.
    group: Option<rustix::process::Pid>,
}
impl RunGuard {
    /// Kills the CLI's process group, logging a failure other than the group already being gone.
    fn kill_group(&self) {
        let Some(group) = self.group else {
            return;
        };
        if let Err(source) = rustix::process::kill_process_group(group, rustix::process::Signal::KILL)
            && source != rustix::io::Errno::SRCH
        {
            tracing::warn!(error = %source, "cannot kill supervisor model process group");
        }
    }
    /// Kills the process group and cgroup, waits for the cgroup to empty and removes it.
    async fn finish(mut self) -> Result<(), ModelError> {
        self.kill_group();
        let Some(cgroup) = self.cgroup.take() else {
            return Ok(());
        };
        let path = cgroup.path().to_path_buf();
        match tokio::task::spawn_blocking(move || cgroup.finish()).await {
            Ok(Ok(_events)) => Ok(()),
            Ok(Err(source)) => match &source {
                FinishRunError::Io { operation, .. } if *operation == "remove cgroup directory" => {
                    tracing::warn!(error = %source, path = %path.display(), "cannot remove supervisor model cgroup");
                    Ok(())
                }
                _ => Err(ModelError::CgroupFinish(source)),
            },
            Err(source) => {
                if let Err(error) = fs::write(path.join("cgroup.kill"), "1\n") {
                    tracing::warn!(error = %error, path = %path.display(), "cannot kill supervisor model cgroup");
                }
                Err(ModelError::CgroupTask(source))
            }
        }
    }
}
impl Drop for RunGuard {
    fn drop(&mut self) {
        self.kill_group();
        if let Some(cgroup) = self.cgroup.take() {
            let kill = cgroup.path().join("cgroup.kill");
            if let Err(source) = fs::write(&kill, "1\n") {
                tracing::warn!(error = %source, path = %kill.display(), "cannot kill cancelled supervisor model cgroup");
            }
        }
    }
}
impl super::run::ModelRun for SandboxedModelRun {
    async fn run_with_room(
        &self,
        events: Vec<WakeEvent>,
        room: Option<super::socket::RoomTurnSession>,
    ) -> Result<(), super::run::RunFailure> {
        self.run_once_with_room(&events, room.as_ref())
            .await
            .map_err(super::run::RunFailure::Model)
    }
    async fn run(&self, events: Vec<WakeEvent>) -> Result<(), super::run::RunFailure> {
        self.run_once(&events).await.map_err(super::run::RunFailure::Model)
    }
}
/// Why preparing or running a supervisor's model failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ModelError {
    /// The private pipe to the carrying run could not receive its authority.
    #[error("cannot deliver room credential to carrying run")]
    RoomHandover(#[source] io::Error),
    /// Assignment polling or launch acknowledgement failed.
    #[error("cannot communicate with the supervisor room")]
    RoomLink(#[source] super::socket::LinkError),
    /// The launch time cannot be represented in persisted state.
    #[error("invalid supervisor launch time")]
    Clock(#[source] agent_core::state::InvalidTimestamp),
    /// A filesystem or process operation for the supervisor model run failed.
    #[error("cannot {0} {1:?}")]
    Io(&'static str, PathBuf, #[source] io::Error),
    /// A variable for the wake prompt could not be prepared.
    #[error("invalid supervisor wake prompt variable")]
    PromptVariable(#[source] VariablesError),
    /// The wake prompt template failed to render.
    #[error("cannot render supervisor wake prompt")]
    RenderPrompt(#[source] PromptError),
    /// A path could not be represented as a validated absolute path.
    #[error("invalid absolute path {0:?}")]
    InvalidPath(PathBuf, #[source] InvalidValue),
    /// A path is not valid UTF-8.
    #[error("non-UTF-8 path {0:?}")]
    NonUtf8Path(PathBuf),
    /// The generated session ID failed validation.
    #[error("invalid generated session id")]
    SessionId(#[source] InvalidValue),
    /// The OS random source failed while generating a session ID.
    #[error("cannot generate random session id")]
    Random(#[source] SysError),
    /// A run ID for the per-run cgroup could not be generated.
    #[error("cannot generate a supervisor model run id")]
    GenerateId(#[source] GenerateIdError),
    /// The per-run cgroup directory could not be created.
    #[error("cannot create supervisor model cgroup")]
    CgroupCreate(#[source] CreateRunError),
    /// The cgroup creation or teardown task ended abnormally.
    #[error("the supervisor model cgroup task ended abnormally")]
    CgroupTask(#[source] tokio::task::JoinError),
    /// The per-run cgroup could not be killed or finished.
    #[error("cannot finish supervisor model cgroup")]
    CgroupFinish(#[source] FinishRunError),
    /// The CLI adapter could not construct the run specification.
    #[error("cannot build supervisor CLI invocation")]
    BuildRun(#[source] BuildRunError),
    /// The Landlock sandbox rules could not be serialized to JSON.
    #[error("cannot serialize supervisor sandbox rules")]
    SerializeRules(#[source] serde_json::Error),
    /// Room entries could not be encoded in the wake file.
    #[error("cannot serialize supervisor room context")]
    SerializeRoomContext(#[source] serde_json::Error),
    /// The sandboxed model run exited with a non-zero status.
    #[error("supervisor model run exited with {0}")]
    Exited(ExitStatus),
    /// The sandboxed model run exceeded `run_minutes` and was stopped.
    #[error("supervisor model run exceeded {limit:?} and was stopped")]
    TimedOut {
        /// Configured run duration limit.
        limit: Duration,
    },
    /// The CLI account lacks a variable that moves its state out of the default directory.
    #[error("the supervisor CLI needs {variable} in its account environment; otherwise it writes {directory:?}")]
    MissingCliState {
        /// Variable the account must set.
        variable: &'static str,
        /// Default directory the CLI would write without the variable.
        directory: PathBuf,
    },
    /// A writable account grant overlaps the private run directory.
    #[error("the supervisor run directory {0:?} overlaps a writable account grant")]
    RunDirGranted(PathBuf),
    /// The private run directory exists but is not a real directory.
    #[error("the supervisor run directory {0:?} is not a real directory")]
    RunDirNotDirectory(PathBuf),
    /// The document hash state file could not be parsed or serialized.
    #[error("cannot handle supervisor document state {path:?}")]
    DocumentState {
        /// Path of the state file.
        path: PathBuf,
        /// JSON error.
        #[source]
        source: serde_json::Error,
    },
}
/// Prepares the supervisor's working directory for one run: links `skills/` under `.claude/skills/`, `.agents/skills/` and `skills/`, links `documents/`, preserves `notes.md` and `decisions.md`, and writes `wake.md`.
///
/// Returns the wake file path and the document state to save once the run completes successfully.
///
/// # Errors
/// [`ModelError`] when a directory, symlink, or file cannot be created or updated.
fn prepare_work_dir_staged(
    layout: &RunLayout,
    events: &[WakeEvent],
) -> Result<(PathBuf, super::documents::RenderedDocuments), ModelError> {
    prepare_work_dir_with_room(layout, events, None)
}
/// Writes a fresh retained snapshot when this run carries a room assignment.
fn prepare_work_dir_with_room(
    layout: &RunLayout,
    events: &[WakeEvent],
    room: Option<&agent_core::protocol::RoomTurnAssignment>,
) -> Result<(PathBuf, super::documents::RenderedDocuments), ModelError> {
    fs::create_dir_all(&layout.work_dir).map_err(|s| ModelError::Io("create work dir", layout.work_dir.clone(), s))?;
    ensure_real_dir(&layout.work_dir, "create work dir")?;
    ensure_temp_dir(&layout.work_dir)?;
    for rel in ["skills", ".claude/skills", ".agents/skills"] {
        replace_symlink(&layout.work_dir.join(rel), &layout.skills_dir)?;
    }
    replace_symlink(&layout.work_dir.join("documents"), &layout.documents_dir)?;
    for name in ["notes.md", "decisions.md"] {
        let path = layout.work_dir.join(name);
        if let Err(err) = OpenOptions::new().write(true).create_new(true).open(&path)
            && err.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(ModelError::Io("create persistent file", path, err));
        }
    }
    let wake_path = layout.work_dir.join("wake.md");
    let documents = super::documents::render_documents(layout)?;
    let body = match room {
        Some(part) => room_context::render_wake_slices(events, &documents.text, Some((&part.preceding, &part.turn))),
        None => room_context::render_wake_contents(events, &documents.text, None),
    }
    .map_err(ModelError::SerializeRoomContext)?;
    write_regular_file(&wake_path, &body, "write wake.md")?;
    Ok((wake_path, documents))
}
/// Test helper that prepares the working directory and saves the document state as a successful run would.
#[cfg(test)]
pub(crate) fn prepare_work_dir(layout: &RunLayout, events: &[WakeEvent]) -> Result<PathBuf, ModelError> {
    let (wake_path, documents) = prepare_work_dir_staged(layout, events)?;
    documents.save_state()?;
    Ok(wake_path)
}
/// Ensures `path` is a real directory, refusing a symlink or other non-directory entry.
fn ensure_real_dir(path: &Path, action: &'static str) -> Result<(), ModelError> {
    let err = |s| ModelError::Io(action, path.to_path_buf(), s);
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(err(io::Error::other("not a real directory"))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(path).map_err(err),
        Err(e) => Err(err(e)),
    }
}
/// Writes `content` to `path` without following a symlink and refuses a non-regular entry.
fn write_regular_file(path: &Path, content: &str, action: &'static str) -> Result<(), ModelError> {
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed();
    let err = |s| ModelError::Io(action, path.to_path_buf(), s);
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).custom_flags(flags);
    let mut file = options.open(path).map_err(err)?;
    if !file.metadata().map_err(err)?.is_file() {
        return Err(err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file")));
    }
    file.write_all(content.as_bytes()).map_err(err)?;
    file.flush().map_err(err)
}
/// Ensures `work_dir/tmp` is a real directory, refusing a symlink a previous model run could have left there.
fn ensure_temp_dir(work_dir: &Path) -> Result<(), ModelError> {
    ensure_real_dir(&work_dir.join("tmp"), "create temp dir")
}
fn replace_symlink(link: &Path, target: &Path) -> Result<(), ModelError> {
    if let Some(parent) = link.parent() {
        ensure_real_dir(parent, "create link parent")?;
    }
    let err = |s| ModelError::Io("link", link.to_path_buf(), s);
    match fs::symlink_metadata(link) {
        Ok(meta) if meta.file_type().is_symlink() => fs::remove_file(link).map_err(err)?,
        Ok(_) => return Err(err(io::Error::new(io::ErrorKind::AlreadyExists, "not a symlink"))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(err(e)),
    }
    symlink(target, link).map_err(err)
}
fn render_event_lines(events: &[WakeEvent]) -> String {
    events
        .iter()
        .map(|e| match e {
            WakeEvent::Proposal { id, command } => format!("- proposal {id}: {command}\n"),
            WakeEvent::ProposalBacklog { first, last } => format!(
                "- proposals {first} through {last}: additional saved proposals; this range may include your own or settled proposals\n"
            ),
            WakeEvent::Question => "- question\n".into(),
            WakeEvent::Notice => "- notice\n".into(),
            WakeEvent::Merge => "- merge\n".into(),
            WakeEvent::Stall => "- stall\n".into(),
            WakeEvent::DaemonSilent => "- daemon_silent\n".into(),
            WakeEvent::Room => "- room\n".into(),
            WakeEvent::Tick => "- tick\n".into(),
        })
        .collect()
}
fn render_wake_prompt(prompts_dir: &Path, name: &SupervisorName, events: &[WakeEvent]) -> Result<String, ModelError> {
    let spec = SupervisorPrompt::Wake.spec();
    let path = prompts_dir.join(spec.path());
    let template = fs::read_to_string(&path).map_err(|s| ModelError::Io("read wake prompt", path, s))?;
    let values = Variables::new().with("supervisor", name.as_str());
    let values = values
        .and_then(|v| v.with("events", render_event_lines(events)))
        .map_err(ModelError::PromptVariable)?;
    spec.render(&template, &values).map_err(ModelError::RenderPrompt)
}
fn cli_home(config: &SandboxedRunConfig) -> &Path {
    config.layout.work_dir.parent().unwrap_or(&config.layout.work_dir)
}
fn write_sandbox_rules(config: &SandboxedRunConfig, run_dir: &Path, path: &Path) -> Result<(), ModelError> {
    let mut document =
        serde_json::to_value(build_sandbox_rules(config, run_dir)?).map_err(ModelError::SerializeRules)?;
    let cli_state = cli_fixed_state(config.cli, cli_home(config))
        .into_iter()
        .map(|path| to_abs(&path))
        .collect::<Result<Vec<_>, _>>()?;
    let map = document
        .as_object_mut()
        .ok_or_else(|| ModelError::SerializeRules(serde_json::Error::io(io::Error::other("rules"))))?;
    if !cli_state.is_empty() {
        let state = serde_json::to_value(cli_state).map_err(ModelError::SerializeRules)?;
        map.insert("cli_state".to_owned(), state);
    }
    let rules_json = serde_json::to_string_pretty(&document).map_err(ModelError::SerializeRules)?;
    write_regular_file(path, &rules_json, "write rules")
}
fn build_sandbox_rules(config: &SandboxedRunConfig, run_dir: &Path) -> Result<SandboxRules, ModelError> {
    if let Some((variable, directory)) = missing_cli_state(config.cli, &config.account_env, cli_home(config)) {
        return Err(ModelError::MissingCliState { variable, directory });
    }
    let mut writable = Vec::new();
    let cli_dirs = cli_granted_paths(config.cli, &config.account_env)
        .into_iter()
        .map(|(_, path)| path)
        .chain(cli_fixed_state(config.cli, cli_home(config)));
    for dir in [config.layout.work_dir.clone()].into_iter().chain(cli_dirs) {
        fs::create_dir_all(&dir).map_err(|s| ModelError::Io("create writable dir", dir.clone(), s))?;
        writable.push(to_abs(&dir)?);
    }
    let run_resolved =
        fs::canonicalize(run_dir).map_err(|s| ModelError::Io("resolve run dir", run_dir.to_path_buf(), s))?;
    for dir in &writable {
        let resolved = fs::canonicalize(dir.as_path())
            .map_err(|s| ModelError::Io("resolve writable dir", dir.as_path().to_path_buf(), s))?;
        if overlaps_any(&run_resolved, &[resolved]) {
            return Err(ModelError::RunDirGranted(run_dir.to_path_buf()));
        }
    }
    let mut readable = vec![
        to_abs(&config.layout.skills_dir)?,
        to_abs(&config.layout.documents_dir)?,
        to_abs(&config.supervisor_dir)?,
        to_abs(run_dir)?,
    ];
    let bins = [config.agent_bin.as_path(), config.program.as_path()];
    let extra = config.readable_mounts.iter().map(PathBuf::as_path).chain(
        bins.into_iter()
            .filter_map(|bin| bin.parent().filter(|p| p.is_absolute())),
    );
    for path in extra {
        readable.push(to_abs(path)?);
    }
    let connectable = config
        .connectable_sockets
        .iter()
        .map(|p| to_abs(p))
        .collect::<Result<Vec<_>, _>>()?;
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map_or_else(|| cli_home(config).to_path_buf(), PathBuf::from);
    Ok(supervisor_rules(
        &writable,
        &readable,
        &connectable,
        &home,
        &config.agents_home,
        &config.name,
    ))
}
fn to_abs(path: &Path) -> Result<AbsolutePath, ModelError> {
    let text = path
        .to_str()
        .ok_or_else(|| ModelError::NonUtf8Path(path.to_path_buf()))?;
    AbsolutePath::try_from(text.to_owned()).map_err(|s| ModelError::InvalidPath(path.to_path_buf(), s))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod backlog_tests;
#[cfg(test)]
mod proposal_tests;
