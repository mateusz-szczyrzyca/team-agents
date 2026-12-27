//! Sandboxed model execution for `agent supervise`: prepares the working directory, builds full Landlock rules, invokes the configured CLI through `agent sandbox-exec`, and enforces `run_minutes`.
use crate::daemon::owner::start::new_session_id;
use crate::environment::SUPERVISOR_DIR_VARIABLE;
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
use agent_runtime::clock::SystemClock;
use rand::SeedableRng;
use rand::rngs::{StdRng, SysError, SysRng};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
/// Directories that a supervisor's model run works in and links into its working directory.
#[derive(Debug, Clone)]
#[expect(clippy::struct_field_names, reason = "directory fields name the mounts they hold")]
pub(crate) struct RunLayout {
    /// Working directory inside the state volume (holds `notes.md`, `decisions.md`, `wake.md` and links).
    pub(crate) work_dir: PathBuf,
    /// Directory of the repository's skills (`skills/`), linked as `skills/`, `.claude/skills/` and `.agents/skills/`.
    pub(crate) skills_dir: PathBuf,
    /// Directory of the human's supervision documents (`AGENTS_HOME/supervision/documents/`), linked as `documents/`.
    pub(crate) documents_dir: PathBuf,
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
        let created = tokio::task::spawn_blocking(move || tree.create_run(&task, &run))
            .await
            .map_err(ModelError::CgroupTask)?;
        let run = created.map_err(ModelError::CgroupCreate)?;
        ensure_cgroup_procs(&run)?;
        Ok(Some(run))
    }
    /// Executes one sandboxed model run for `events`.
    /// # Errors
    /// [`ModelError`] when preparing the directory, rendering the prompt, launching the CLI, or waiting for it fails.
    pub(crate) async fn run_once(&self, events: &[WakeEvent]) -> Result<(), ModelError> {
        let cfg = &self.config;
        prepare_work_dir(&cfg.layout, events)?;
        let run_dir = cli_home(cfg).join(".run");
        match fs::symlink_metadata(&run_dir) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err(ModelError::RunDirNotDirectory(run_dir.clone())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(ModelError::Io("inspect run dir", run_dir.clone(), err)),
        }
        fs::create_dir_all(&run_dir).map_err(|s| ModelError::Io("create run dir", run_dir.clone(), s))?;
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
        let spec = agent_runtime::cli::adapter_for(cfg.cli)
            .build_run(&request)
            .map_err(ModelError::BuildRun)?;
        let rules_path = run_dir.join("sandbox-rules.json");
        write_sandbox_rules(cfg, &run_dir, &rules_path)?;
        for file in &spec.files {
            if let Some(p) = file.path.as_path().parent() {
                fs::create_dir_all(p).map_err(|s| ModelError::Io("create dir", p.to_path_buf(), s))?;
            }
            fs::write(file.path.as_path(), &file.content)
                .map_err(|s| ModelError::Io("write run file", file.path.as_path().to_path_buf(), s))?;
        }
        let mut guard = RunGuard::new(self.create_cgroup(&mut rng).await?);
        let temp_dir = cfg.layout.work_dir.join("tmp");
        let mut command = Command::new(&cfg.agent_bin);
        command.arg("sandbox-exec");
        if let Some(dir) = guard.path() {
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
            .env("HOME", cli_home(cfg))
            .process_group(0)
            .kill_on_drop(true);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(source) => {
                if let Err(cleanup) = guard.finish().await {
                    tracing::warn!(error = %cleanup, "cannot clean up supervisor model cgroup after spawn failure");
                }
                return Err(ModelError::Io("spawn sandbox-exec", cfg.agent_bin.clone(), source));
            }
        };
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw);
        guard.set_group(group);
        let outcome = match tokio::time::timeout(cfg.run_timeout, child.wait()).await {
            Ok(result) => result
                .map_err(|s| ModelError::Io("wait for model", cfg.agent_bin.clone(), s))
                .and_then(|status| status.success().then_some(()).ok_or(ModelError::Exited(status))),
            Err(_elapsed) => {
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
                return Err(ModelError::TimedOut { limit: cfg.run_timeout });
            }
        };
        let finished = guard.finish().await;
        match (outcome, finished) {
            (Err(original), Err(cleanup)) => {
                tracing::warn!(error = %cleanup, "cannot finish supervisor model cgroup after a failed run");
                Err(original)
            }
            (Err(original), Ok(())) => Err(original),
            (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
}
/// Owns one run's cgroup and process group, killing descendants on completion, timeout or cancellation.
struct RunGuard {
    /// Cgroup of the run, when a cgroup tree is configured.
    cgroup: Option<RunCgroup>,
    /// Process group of the started CLI, when it was spawned.
    group: Option<rustix::process::Pid>,
}
impl RunGuard {
    /// Guards `cgroup` for one run.
    fn new(cgroup: Option<RunCgroup>) -> Self {
        Self { cgroup, group: None }
    }
    /// The run's cgroup directory, when it has one.
    fn path(&self) -> Option<&Path> {
        self.cgroup.as_ref().map(RunCgroup::path)
    }
    /// Records the process group of the spawned CLI.
    fn set_group(&mut self, group: Option<rustix::process::Pid>) {
        self.group = group;
    }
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
    async fn run(&self, events: Vec<WakeEvent>) -> Result<(), super::run::RunFailure> {
        self.run_once(&events).await.map_err(super::run::RunFailure::Model)
    }
}
/// Why preparing or running a supervisor's model failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ModelError {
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
}
/// Ensures the run cgroup has `cgroup.procs` for `sandbox-exec` to join; cgroupfs creates it with the directory.
fn ensure_cgroup_procs(cgroup: &RunCgroup) -> Result<(), ModelError> {
    let path = cgroup.path().join("cgroup.procs");
    match fs::metadata(&path) {
        Ok(_) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map(|_| ())
            .map_err(|source| ModelError::Io("create cgroup.procs", path, source)),
        Err(source) => Err(ModelError::Io("inspect cgroup.procs", path, source)),
    }
}
/// Prepares the supervisor's working directory for one run: links `skills/` under `.claude/skills/`, `.agents/skills/` and `skills/`, links `documents/`, preserves `notes.md` and `decisions.md`, and writes `wake.md`.
/// # Errors
/// [`ModelError`] when a directory, symlink, or file cannot be created or updated.
pub(crate) fn prepare_work_dir(layout: &RunLayout, events: &[WakeEvent]) -> Result<PathBuf, ModelError> {
    fs::create_dir_all(&layout.work_dir).map_err(|s| ModelError::Io("create work dir", layout.work_dir.clone(), s))?;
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
    let body = format!("# Wake events\n\n{}", render_event_lines(events));
    fs::write(&wake_path, body).map_err(|s| ModelError::Io("write wake.md", wake_path.clone(), s))?;
    Ok(wake_path)
}
/// Ensures `work_dir/tmp` is a real directory, refusing a symlink a previous model run could have left there.
fn ensure_temp_dir(work_dir: &Path) -> Result<(), ModelError> {
    let tmp = work_dir.join("tmp");
    match fs::create_dir(&tmp) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => match fs::symlink_metadata(&tmp) {
            Ok(meta) if meta.file_type().is_dir() => Ok(()),
            Ok(_) => Err(ModelError::Io(
                "create temp dir",
                tmp,
                io::Error::new(io::ErrorKind::AlreadyExists, "not a real directory"),
            )),
            Err(err) => Err(ModelError::Io("inspect temp dir", tmp, err)),
        },
        Err(err) => Err(ModelError::Io("create temp dir", tmp, err)),
    }
}
fn replace_symlink(link: &Path, target: &Path) -> Result<(), ModelError> {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).map_err(|s| ModelError::Io("create link parent", parent.to_path_buf(), s))?;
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
            WakeEvent::Question => "- question\n",
            WakeEvent::Notice => "- notice\n",
            WakeEvent::Merge => "- merge\n",
            WakeEvent::Stall => "- stall\n",
            WakeEvent::DaemonSilent => "- daemon_silent\n",
            WakeEvent::Tick => "- tick\n",
        })
        .collect()
}
fn render_wake_prompt(prompts_dir: &Path, name: &SupervisorName, events: &[WakeEvent]) -> Result<String, ModelError> {
    let spec = SupervisorPrompt::Wake.spec();
    let path = prompts_dir.join(spec.path());
    let template = fs::read_to_string(&path).map_err(|s| ModelError::Io("read wake prompt", path, s))?;
    let values = Variables::new()
        .with("supervisor", name.as_str())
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
        .iter()
        .map(|path| to_abs(path))
        .collect::<Result<Vec<_>, _>>()?;
    let Some(map) = document.as_object_mut() else {
        return Err(ModelError::SerializeRules(serde_json::Error::io(io::Error::other(
            "rules document is not an object",
        ))));
    };
    if !cli_state.is_empty() {
        map.insert(
            "cli_state".to_owned(),
            serde_json::to_value(cli_state).map_err(ModelError::SerializeRules)?,
        );
    }
    let rules_json = serde_json::to_string_pretty(&document).map_err(ModelError::SerializeRules)?;
    fs::write(path, rules_json).map_err(|s| ModelError::Io("write rules", path.to_path_buf(), s))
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
    Ok(supervisor_rules(&writable, &readable, &connectable))
}
fn to_abs(path: &Path) -> Result<AbsolutePath, ModelError> {
    let text = path
        .to_str()
        .ok_or_else(|| ModelError::NonUtf8Path(path.to_path_buf()))?;
    AbsolutePath::try_from(text.to_owned()).map_err(|s| ModelError::InvalidPath(path.to_path_buf(), s))
}
