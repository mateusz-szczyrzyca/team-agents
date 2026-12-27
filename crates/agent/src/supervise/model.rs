//! Sandboxed model execution for `agent supervise`: prepares the working directory, builds full Landlock rules,
//! invokes the configured CLI through `agent sandbox-exec`, and enforces `run_minutes`.

use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::ExitStatus,
    time::Duration,
};

use agent_core::cli::{BuildRunError, RunMode, RunRequest, SessionId};
use agent_core::config::{AbsolutePath, CliArgs, EnvName, InvalidValue, ModelName, Program, SupervisorName, ValueRule};
use agent_core::kinds::CliKind;
use agent_core::prompt::{PromptError, SupervisorPrompt, Variables, VariablesError};
use agent_core::sandbox::{SandboxRules, cli_granted_paths, supervisor_rules};
use agent_core::supervise::WakeEvent;
use rand::{
    TryRng,
    rngs::{SysError, SysRng},
};
use tokio::process::Command;

/// Environment variable set on every supervisor model run, naming the directory of its token.
pub(crate) const SUPERVISOR_DIR_ENV: &str = "AGENT_SUPERVISOR_DIR";
/// The file in the supervisor's working directory that holds this run's wake events.
const WAKE_FILE: &str = "wake.md";
/// The persistent supervisor files kept across runs.
const PERSISTENT_FILES: [&str; 2] = ["notes.md", "decisions.md"];
/// Subdirectory of the working directory holding per-run CLI configuration and sandbox rules.
const RUN_DIR: &str = ".run";
/// Name of the serialized Landlock rules file written for each run.
const SANDBOX_RULES_FILE: &str = "sandbox-rules.json";

/// Directories that a supervisor's model run works in and links into its working directory.
#[derive(Debug, Clone)]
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
}

impl SandboxedModelRun {
    /// Creates a sandboxed runner from `config`.
    #[must_use]
    pub(crate) const fn new(config: SandboxedRunConfig) -> Self {
        Self { config }
    }
    /// Executes one sandboxed model run for `events`.
    ///
    /// # Errors
    /// [`ModelError`] when preparing the directory, rendering the prompt, launching the CLI, or waiting for it fails.
    pub(crate) async fn run_once(&self, events: &[WakeEvent]) -> Result<(), ModelError> {
        prepare_work_dir(&self.config.layout, events)?;
        let run_dir = self.config.layout.work_dir.join(RUN_DIR);
        fs::create_dir_all(&run_dir).map_err(|s| ModelError::Io("create run dir", run_dir.clone(), s))?;
        let request = RunRequest {
            program: self.config.program.clone(),
            model: self.config.model.clone(),
            extra_args: self.config.extra_args.clone(),
            mode: RunMode::New {
                session_id: new_session_id()?,
            },
            prompt: render_wake_prompt(&self.config.prompts_dir, &self.config.name, events)?,
            working_dir: to_abs(&self.config.layout.work_dir)?,
            run_dir: to_abs(&run_dir)?,
            mcp_servers: BTreeMap::new(),
            context: self.config.context,
            output: self.config.output,
        };
        let spec = agent_runtime::cli::adapter_for(self.config.cli)
            .build_run(&request)
            .map_err(ModelError::BuildRun)?;
        for file in &spec.files {
            if let Some(p) = file.path.as_path().parent() {
                fs::create_dir_all(p).map_err(|s| ModelError::Io("create dir", p.to_path_buf(), s))?;
            }
            fs::write(file.path.as_path(), &file.content)
                .map_err(|s| ModelError::Io("write run file", file.path.as_path().to_path_buf(), s))?;
        }
        let rules_path = run_dir.join(SANDBOX_RULES_FILE);
        let rules_json =
            serde_json::to_string_pretty(&build_sandbox_rules(&self.config)?).map_err(ModelError::SerializeRules)?;
        fs::write(&rules_path, rules_json).map_err(|s| ModelError::Io("write rules", rules_path.clone(), s))?;
        let mut child = Command::new(&self.config.agent_bin)
            .args(["sandbox-exec", "--rules"])
            .arg(&rules_path)
            .arg("--")
            .arg(spec.program.as_path())
            .args(&spec.args)
            .current_dir(&self.config.layout.work_dir)
            .env(SUPERVISOR_DIR_ENV, &self.config.supervisor_dir)
            .env("HOME", &self.config.layout.work_dir)
            .envs(self.config.account_env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .kill_on_drop(true)
            .spawn()
            .map_err(|s| ModelError::Io("spawn sandbox-exec", self.config.agent_bin.clone(), s))?;
        let status = match tokio::time::timeout(self.config.run_timeout, child.wait()).await {
            Ok(result) => result.map_err(|s| ModelError::Io("wait for model", self.config.agent_bin.clone(), s))?,
            Err(_elapsed) => {
                if let Err(e) = child.kill().await
                    && e.kind() != io::ErrorKind::InvalidInput
                {
                    tracing::warn!(error = %e, "cannot kill timed-out supervisor model process");
                }
                if let Err(e) = child.wait().await {
                    tracing::warn!(error = %e, "cannot reap timed-out supervisor model process");
                }
                return Err(ModelError::TimedOut {
                    limit: self.config.run_timeout,
                });
            }
        };
        status.success().then_some(()).ok_or(ModelError::Exited(status))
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
    /// The generated session ID failed validation.
    #[error("invalid generated session id")]
    SessionId(#[source] InvalidValue),
    /// The OS random source failed while generating a session ID.
    #[error("cannot generate random session id")]
    Random(#[source] SysError),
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
}

/// Prepares the supervisor's working directory for one run: links `skills/` under `.claude/skills/`, `.agents/skills/`
/// and `skills/`, links `documents/`, preserves `notes.md` and `decisions.md`, and writes `wake.md`.
///
/// # Errors
/// [`ModelError`] when a directory, symlink, or file cannot be created or updated.
pub(crate) fn prepare_work_dir(layout: &RunLayout, events: &[WakeEvent]) -> Result<PathBuf, ModelError> {
    fs::create_dir_all(&layout.work_dir).map_err(|s| ModelError::Io("create work dir", layout.work_dir.clone(), s))?;
    for rel in ["skills", ".claude/skills", ".agents/skills"] {
        replace_symlink(&layout.work_dir.join(rel), &layout.skills_dir)?;
    }
    replace_symlink(&layout.work_dir.join("documents"), &layout.documents_dir)?;
    for name in PERSISTENT_FILES {
        let path = layout.work_dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_file) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(s) => return Err(ModelError::Io("create persistent file", path, s)),
        }
    }
    let wake_path = layout.work_dir.join(WAKE_FILE);
    let body = format!("# Wake events\n\n{}", render_event_lines(events));
    fs::write(&wake_path, body).map_err(|s| ModelError::Io("write wake.md", wake_path.clone(), s))?;
    Ok(wake_path)
}
/// Replaces any existing symlink at `link` with a symlink pointing to `target`, creating parent directories first.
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
/// Renders one bullet line per wake event for `wake.md` and the wake prompt.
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
/// Reads and renders `prompts/supervisor/wake.md` for `name` and `events`.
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
/// Builds the full Landlock sandbox rules for `config`.
fn build_sandbox_rules(config: &SandboxedRunConfig) -> Result<SandboxRules, ModelError> {
    let mut writable = vec![to_abs(&config.layout.work_dir)?];
    for (_, path) in cli_granted_paths(config.cli, &config.account_env) {
        writable.push(to_abs(&path)?);
    }
    let mut readable = vec![
        to_abs(&config.layout.skills_dir)?,
        to_abs(&config.layout.documents_dir)?,
        to_abs(&config.supervisor_dir)?,
    ];
    for path in &config.readable_mounts {
        readable.push(to_abs(path)?);
    }
    for bin in [config.agent_bin.as_path(), config.program.as_path()] {
        if let Some(parent) = bin.parent().filter(|p| p.is_absolute()) {
            readable.push(to_abs(parent)?);
        }
    }
    let connectable = config
        .connectable_sockets
        .iter()
        .map(|p| to_abs(p))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(supervisor_rules(&writable, &readable, &connectable))
}
/// Converts a filesystem path into a validated [`AbsolutePath`].
fn to_abs(path: &Path) -> Result<AbsolutePath, ModelError> {
    let text = path.to_str().ok_or_else(|| {
        ModelError::InvalidPath(
            path.to_path_buf(),
            InvalidValue {
                what: "path",
                value: path.display().to_string(),
                rule: ValueRule::Empty,
            },
        )
    })?;
    AbsolutePath::try_from(text.to_owned()).map_err(|s| ModelError::InvalidPath(path.to_path_buf(), s))
}
/// Generates a fresh RFC 4122 version-4 UUID as a [`SessionId`].
fn new_session_id() -> Result<SessionId, ModelError> {
    let mut b = [0_u8; 16];
    SysRng.try_fill_bytes(&mut b).map_err(ModelError::Random)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let v = u128::from_be_bytes(b);
    let (a, c, d, e, f) = (
        v >> 96,
        (v >> 80) & 0xffff,
        (v >> 64) & 0xffff,
        (v >> 48) & 0xffff,
        v & 0xffff_ffff_ffff,
    );
    SessionId::try_from(format!("{a:08x}-{c:04x}-{d:04x}-{e:04x}-{f:012x}")).map_err(ModelError::SessionId)
}
