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

use agent_core::{
    cli::{BuildRunError, RunMode, RunRequest, SessionId},
    config::{AbsolutePath, CliArgs, EnvName, InvalidValue, ModelName, Program, SupervisorName},
    kinds::CliKind,
    prompt::{PromptError, SupervisorPrompt, Variables, VariablesError},
    sandbox::{cli_granted_paths, supervisor_rules},
    supervise::WakeEvent,
};
use rand::{
    TryRng,
    rngs::{SysError, SysRng},
};
use tokio::process::Command;

/// Environment variable set on every supervisor model run, naming the directory of its token.
#[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
pub(crate) const SUPERVISOR_DIR_ENV: &str = "AGENT_SUPERVISOR_DIR";
/// The file in the supervisor's working directory that holds this run's wake events.
const WAKE_FILE: &str = "wake.md";
/// The persistent supervisor files kept across runs.
const PERSISTENT_FILES: [&str; 2] = ["notes.md", "decisions.md"];
/// Subdirectory of the working directory that holds per-run CLI configuration and sandbox rules.
const RUN_DIR: &str = ".run";
/// Name of the serialized Landlock rules file written for each run.
const SANDBOX_RULES_FILE: &str = "sandbox-rules.json";
/// Length of a canonical hyphenated UUID string.
const UUID_LEN: usize = 36;
/// Hex-digit indices before which UUID hyphens are inserted.
const UUID_DASHES: [usize; 4] = [8, 12, 16, 20];

/// Directories that a supervisor's model run works in and links into its working directory.
#[derive(Debug, Clone)]
#[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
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
#[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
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
#[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
pub(crate) struct SandboxedModelRun {
    /// Immutable configuration for every model run of this supervisor.
    config: SandboxedRunConfig,
}

impl SandboxedModelRun {
    /// Creates a sandboxed runner from `config`.
    #[must_use]
    #[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
    pub(crate) const fn new(config: SandboxedRunConfig) -> Self {
        Self { config }
    }

    /// Executes one sandboxed model run for `events`.
    ///
    /// # Errors
    /// [`ModelError`] when preparing the directory, rendering the prompt, launching the CLI, or waiting for it fails.
    #[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
    pub(crate) async fn run_once(&self, events: &[WakeEvent]) -> Result<(), ModelError> {
        prepare_work_dir(&self.config.layout, events)?;
        let run_dir = self.config.layout.work_dir.join(RUN_DIR);
        create_dir(&run_dir)?;
        let prompt = render_wake_prompt(&self.config.prompts_dir, &self.config.name, events)?;
        let request = RunRequest {
            program: self.config.program.clone(),
            model: self.config.model.clone(),
            extra_args: self.config.extra_args.clone(),
            mode: RunMode::New {
                session_id: new_session_id()?,
            },
            prompt,
            working_dir: to_absolute_path(&self.config.layout.work_dir)?,
            run_dir: to_absolute_path(&run_dir)?,
            mcp_servers: BTreeMap::new(),
            context: self.config.context,
            output: self.config.output,
        };
        let spec = agent_runtime::cli::adapter_for(self.config.cli)
            .build_run(&request)
            .map_err(ModelError::BuildRun)?;
        for file in &spec.files {
            if let Some(parent) = file.path.as_path().parent() {
                create_dir(parent)?;
            }
            fs::write(file.path.as_path(), &file.content).map_err(|source| ModelError::Write {
                path: file.path.as_path().to_path_buf(),
                source,
            })?;
        }
        let rules = build_sandbox_rules(&self.config)?;
        let rules_path = run_dir.join(SANDBOX_RULES_FILE);
        let rules_json = serde_json::to_string_pretty(&rules).map_err(ModelError::SerializeRules)?;
        fs::write(&rules_path, rules_json).map_err(|source| ModelError::Write {
            path: rules_path.clone(),
            source,
        })?;

        let mut cmd = Command::new(&self.config.agent_bin);
        cmd.args(["sandbox-exec", "--rules"])
            .arg(&rules_path)
            .arg("--")
            .arg(spec.program.as_path())
            .args(&spec.args)
            .current_dir(&self.config.layout.work_dir)
            .env(SUPERVISOR_DIR_ENV, &self.config.supervisor_dir)
            .env("HOME", &self.config.layout.work_dir)
            .envs(self.config.account_env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|source| ModelError::Spawn {
            program: self.config.agent_bin.clone(),
            source,
        })?;
        let status = match tokio::time::timeout(self.config.run_timeout, child.wait()).await {
            Ok(result) => result.map_err(ModelError::Wait)?,
            Err(_elapsed) => {
                if let Err(error) = child.kill().await
                    && error.kind() != io::ErrorKind::InvalidInput
                {
                    tracing::warn!(%error, "cannot kill timed-out supervisor model process");
                }
                if let Err(error) = child.wait().await {
                    tracing::warn!(%error, "cannot reap timed-out supervisor model process");
                }
                return Err(ModelError::TimedOut {
                    limit: self.config.run_timeout,
                });
            }
        };
        if !status.success() {
            return Err(ModelError::Exited { status });
        }
        Ok(())
    }
}

/// Why preparing or running a supervisor's model failed.
#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
pub(crate) enum ModelError {
    /// A directory of the supervisor's working space could not be created.
    #[error("cannot create supervisor directory {path:?}")]
    CreateDir {
        /// Directory being created.
        path: PathBuf,
        /// Operating system failure.
        source: io::Error,
    },
    /// A symlink in the supervisor's working directory could not be created or replaced.
    #[error("cannot link {link:?} to {target:?}")]
    Link {
        /// Symlink path in the working directory.
        link: PathBuf,
        /// Target path the symlink points to.
        target: PathBuf,
        /// Operating system failure.
        source: io::Error,
    },
    /// A file in the supervisor's working directory could not be written.
    #[error("cannot write supervisor file {path:?}")]
    Write {
        /// File being written.
        path: PathBuf,
        /// Operating system failure.
        source: io::Error,
    },
    /// The supervisor's wake prompt template could not be read.
    #[error("cannot read supervisor wake prompt {path:?}")]
    ReadPrompt {
        /// Prompt template path.
        path: PathBuf,
        /// Operating system failure.
        source: io::Error,
    },
    /// A variable for the wake prompt could not be prepared.
    #[error("invalid supervisor wake prompt variable")]
    PromptVariable(#[source] VariablesError),
    /// The wake prompt template failed to render.
    #[error("cannot render supervisor wake prompt")]
    RenderPrompt(#[source] PromptError),
    /// A path could not be represented as a validated absolute path.
    #[error("invalid absolute path {path:?}")]
    InvalidPath {
        /// Offending path.
        path: PathBuf,
        /// Validation failure.
        source: InvalidValue,
    },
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
    /// Spawning `agent sandbox-exec` failed.
    #[error("cannot spawn supervisor sandbox wrapper {program:?}")]
    Spawn {
        /// Wrapper executable path.
        program: PathBuf,
        /// Operating system failure.
        source: io::Error,
    },
    /// Waiting for the sandboxed model run process failed.
    #[error("cannot wait for supervisor model process")]
    Wait(#[source] io::Error),
    /// The sandboxed model run exited with a non-zero status.
    #[error("supervisor model run exited with {status}")]
    Exited {
        /// Process exit status.
        status: ExitStatus,
    },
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
#[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
pub(crate) fn prepare_work_dir(layout: &RunLayout, events: &[WakeEvent]) -> Result<PathBuf, ModelError> {
    create_dir(&layout.work_dir)?;
    for rel in ["skills", ".claude/skills", ".agents/skills"] {
        replace_symlink(&layout.work_dir.join(rel), &layout.skills_dir)?;
    }
    replace_symlink(&layout.work_dir.join("documents"), &layout.documents_dir)?;
    for name in PERSISTENT_FILES {
        ensure_file(&layout.work_dir.join(name))?;
    }
    let wake_path = layout.work_dir.join(WAKE_FILE);
    fs::write(&wake_path, render_wake_file(events)).map_err(|source| ModelError::Write {
        path: wake_path.clone(),
        source,
    })?;
    Ok(wake_path)
}

/// Creates `path` and its parents.
fn create_dir(path: &Path) -> Result<(), ModelError> {
    fs::create_dir_all(path).map_err(|source| ModelError::CreateDir {
        path: path.to_path_buf(),
        source,
    })
}

/// Replaces any existing symlink at `link` with a symlink pointing to `target`, creating parent directories first.
fn replace_symlink(link: &Path, target: &Path) -> Result<(), ModelError> {
    if let Some(parent) = link.parent() {
        create_dir(parent)?;
    }
    match fs::symlink_metadata(link) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::remove_file(link).map_err(|source| ModelError::Link {
                link: link.to_path_buf(),
                target: target.to_path_buf(),
                source,
            })?;
        }
        Ok(_) => {
            return Err(ModelError::Link {
                link: link.to_path_buf(),
                target: target.to_path_buf(),
                source: io::Error::new(io::ErrorKind::AlreadyExists, "existing entry is not a symlink"),
            });
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(ModelError::Link {
                link: link.to_path_buf(),
                target: target.to_path_buf(),
                source,
            });
        }
    }
    symlink(target, link).map_err(|source| ModelError::Link {
        link: link.to_path_buf(),
        target: target.to_path_buf(),
        source,
    })
}

/// Creates an empty file at `path` if absent, leaving existing contents untouched across runs.
fn ensure_file(path: &Path) -> Result<(), ModelError> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(_file) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(source) => Err(ModelError::Write {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Renders the wake events of one run as Markdown for `wake.md`.
fn render_wake_file(events: &[WakeEvent]) -> String {
    format!("# Wake events\n\n{}", render_event_lines(events))
}

/// Renders one bullet line per wake event for `wake.md` and the wake prompt.
fn render_event_lines(events: &[WakeEvent]) -> String {
    let mut out = String::new();
    for event in events {
        out.push_str("- ");
        out.push_str(event_label(*event));
        out.push('\n');
    }
    out
}

/// Human-readable label for one wake event in `wake.md`.
const fn event_label(event: WakeEvent) -> &'static str {
    match event {
        WakeEvent::Question => "question",
        WakeEvent::Notice => "notice",
        WakeEvent::Merge => "merge",
        WakeEvent::Stall => "stall",
        WakeEvent::DaemonSilent => "daemon_silent",
        WakeEvent::Tick => "tick",
    }
}

/// Reads and renders `prompts/supervisor/wake.md` for `name` and `events`.
fn render_wake_prompt(prompts_dir: &Path, name: &SupervisorName, events: &[WakeEvent]) -> Result<String, ModelError> {
    let spec = SupervisorPrompt::Wake.spec();
    let path = prompts_dir.join(spec.path());
    let template = fs::read_to_string(&path).map_err(|source| ModelError::ReadPrompt { path, source })?;
    let values = Variables::new()
        .with("supervisor", name.as_str())
        .and_then(|v| v.with("events", render_event_lines(events)))
        .map_err(ModelError::PromptVariable)?;
    spec.render(&template, &values).map_err(ModelError::RenderPrompt)
}

/// Builds the full Landlock sandbox rules for `config`.
fn build_sandbox_rules(config: &SandboxedRunConfig) -> Result<agent_core::sandbox::SandboxRules, ModelError> {
    let mut writable = vec![to_absolute_path(&config.layout.work_dir)?];
    for (_, path) in cli_granted_paths(config.cli, &config.account_env) {
        writable.push(to_absolute_path(&path)?);
    }
    let mut readable = vec![
        to_absolute_path(&config.layout.skills_dir)?,
        to_absolute_path(&config.layout.documents_dir)?,
        to_absolute_path(&config.supervisor_dir)?,
    ];
    for path in &config.readable_mounts {
        readable.push(to_absolute_path(path)?);
    }
    if let Some(parent) = config.agent_bin.parent().filter(|p| p.is_absolute()) {
        readable.push(to_absolute_path(parent)?);
    }
    let program_path = config.program.as_path();
    if let Some(parent) = program_path.parent().filter(|p| p.is_absolute()) {
        readable.push(to_absolute_path(parent)?);
    }
    let connectable = config
        .connectable_sockets
        .iter()
        .map(|p| to_absolute_path(p))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(supervisor_rules(&writable, &readable, &connectable))
}

/// Converts a filesystem path into a validated [`AbsolutePath`].
fn to_absolute_path(path: &Path) -> Result<AbsolutePath, ModelError> {
    let text = path.to_str().ok_or_else(|| ModelError::InvalidPath {
        path: path.to_path_buf(),
        source: InvalidValue {
            what: "path",
            value: path.display().to_string(),
            rule: agent_core::config::ValueRule::Empty,
        },
    })?;
    AbsolutePath::try_from(text.to_owned()).map_err(|source| ModelError::InvalidPath {
        path: path.to_path_buf(),
        source,
    })
}

/// Generates a fresh RFC 4122 version-4 UUID as a [`SessionId`].
fn new_session_id() -> Result<SessionId, ModelError> {
    let mut bytes = [0_u8; 16];
    SysRng.try_fill_bytes(&mut bytes).map_err(ModelError::Random)?;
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
    SessionId::try_from(text).map_err(ModelError::SessionId)
}
