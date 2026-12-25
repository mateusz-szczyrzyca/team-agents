//! The daemon: the single owner of the state and of every model run.
//!
//! One daemon runs per home (the lock of [`StateStore`]); every other command and the dashboard are clients of its
//! socket (`docs/architecture.md`, "Process model"). The daemon is a small group of tasks that talk through channels:
//!
//! - the **owner** holds the state and is the only one that changes it: it answers requests, starts a run for every
//!   queued task, applies the end of each run, wakes paused tasks and publishes events;
//! - the **server** accepts connections on the socket and passes their requests to the owner;
//! - the **notifier** delivers the notifications the owner asks for;
//! - the **gate service** runs the repository's gate for the tasks that ask, one at a time on the machine.
//!
//! Cancelling the shutdown token stops them in order: the server stops accepting, the owner stops its runs and records
//! them as interrupted, the notifier delivers what is queued, and the socket is removed.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use agent_core::config::{AbsolutePath, Config, OpenQuestions, RepoName, SupervisorName};
use agent_core::decide::control::{Listener, TokenRequirement};
use agent_core::local_time::Zone;
use agent_core::log::LogEvent;
use agent_core::protocol::ControlToken;
use agent_runtime::agentbus::AgentBus;
use agent_runtime::autopilot_prompts::{AutopilotPrompts, AutopilotPromptsError};
use agent_runtime::checks_prompts::{ChecksPrompts, ChecksPromptsError};
use agent_runtime::clock::SharedClock;
use agent_runtime::control_tokens::{
    RunTokens, RuntimeSecrets, TokenError, remove_owner, write_owner, write_supervisor_tokens,
};
use agent_runtime::editor::{SocketDirs, VscodeOpener};
use agent_runtime::harness_prompts::{HarnessPrompts, HarnessPromptsError};
use agent_runtime::history::{HistoryLayer, Scoped};
use agent_runtime::notify::Notifier;
use agent_runtime::process::Supervisor;
use agent_runtime::process::error_chain;
use agent_runtime::prompts::{
    ProjectRuleFiles, ProjectRuleFilesError, PromptLoadError, PromptLoader, read_project_rule_files,
};
use agent_runtime::questions_prompts::{QuestionsPrompts, QuestionsPromptsError};
use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::{Home, StateStore, StoreError};
use agent_runtime::team_prompts::{TeamPrompts, TeamPromptsError};
use agent_runtime::text_file::{ReplaceError, replace_text_file};
use rand::SeedableRng;
use rand::rngs::{StdRng, SysError, SysRng};
use tokio::sync::{broadcast, mpsc};
use tokio::task::{JoinError, JoinSet};
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use self::owner::{CommitLooks, EVENT_BACKLOG, INBOX, MAX_RUNS, Owner, OwnerError, OwnerParts, Pulls, PullsError};
use self::server::ServerError;

mod access;
mod bus_host;
mod bus_security;
mod checks;
mod control;
mod gate;
mod history;
mod merge;
mod notice;
mod notifier;
mod opener;
mod owner;
mod pr;
mod questions;
mod recovery;
mod resources;
mod review;
#[cfg(test)]
#[path = "tests/round_fixture.rs"]
mod round_fixture;
mod server;
mod settle;
mod team;

#[cfg(test)]
mod tests;

/// How often the daemon looks for paused tasks that are due, in production.
pub(crate) const TICK: Duration = Duration::from_secs(5);

/// How often and how long the daemon waits, apart from what the configuration says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Timings {
    /// The time between two looks for paused tasks that are due.
    pub(crate) tick: Duration,
    /// How the engine watches its runs.
    pub(crate) run: RunTimings,
}

/// What a daemon needs to start.
#[derive(Debug, Clone)]
pub(crate) struct DaemonSetup {
    /// The home.
    pub(crate) home: Home,
    /// The directory of the prompt files.
    pub(crate) prompts_dir: PathBuf,
    /// The clock that stamps everything.
    pub(crate) clock: SharedClock,
    /// The zone the times a person reads are written in.
    pub(crate) zone: Zone,
    /// The machine's offset from UTC, with which a reset time without a zone is read.
    pub(crate) local_offset: time::UtcOffset,
    /// The timings, or `None` for those the configuration gives.
    pub(crate) timings: Option<Timings>,
    /// The directory containing the daemon's own executable, or `None` to resolve `std::env::current_exe()`.
    pub(crate) agent_binary_dir: Option<AbsolutePath>,
}

/// Why the daemon stopped with an error.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DaemonError {
    /// Another daemon owns the home.
    #[error("the agent daemon is already running: {path:?} is locked by it; use another AGENTS_HOME for a second one")]
    AlreadyRunning {
        /// The lock file.
        path: PathBuf,
    },
    /// The home cannot be opened or its state read or saved.
    #[error("the state store of the daemon failed")]
    Store(#[from] StoreError),
    /// The settings cannot be read.
    #[error("cannot read the settings of the home")]
    Settings(#[from] SettingsError),
    /// The directory of the daemon's configuration copies for its runs cannot be used.
    #[error("the run configuration directory {path:?} cannot be used")]
    RunConfigDir {
        /// The directory.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: std::io::Error,
    },
    /// The daemon cannot write a configuration copy for its runs.
    #[error("cannot write the run configuration copy {path:?}")]
    RunConfigCopy {
        /// The copy file.
        path: PathBuf,
        /// What failed while replacing the file.
        #[source]
        source: ReplaceError,
    },
    /// The daemon cannot remove a stale rules copy for its runs.
    #[error("cannot remove the stale run configuration copy {path:?}")]
    RunConfigRemove {
        /// The stale copy file.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: std::io::Error,
    },
    /// The prompts of the harness cannot be loaded.
    #[error("cannot load the texts of the harness")]
    HarnessPrompts(#[from] HarnessPromptsError),
    /// The texts of the teams cannot be loaded.
    #[error("cannot load the texts of the teams")]
    TeamPrompts(#[from] TeamPromptsError),
    /// The texts of the questions cannot be loaded.
    #[error("cannot load the texts of the questions")]
    QuestionsPrompts(#[from] QuestionsPromptsError),
    /// The texts of the pull requests and the reviews cannot be loaded.
    #[error("cannot load the texts of the pull requests and the reviews")]
    AutopilotPrompts(#[from] AutopilotPromptsError),
    /// A text of the checks before a review cannot be used.
    #[error("the texts of the checks before a review cannot be used")]
    ChecksPrompts(#[from] ChecksPromptsError),
    /// The autopilot cannot be set up from the settings.
    #[error("cannot set up the pull requests of the autopilot")]
    Pulls(#[from] PullsError),
    /// The rules cannot be loaded.
    #[error("cannot load the rules")]
    Prompts(#[from] PromptLoadError),
    /// The named rules texts of the repositories cannot be loaded.
    #[error("cannot load the rules texts named by [repo.prompts]")]
    ProjectRules(#[from] ProjectRuleFilesError),
    /// The operating system gives no entropy for the IDs.
    #[error("cannot seed the generator of IDs from the operating system")]
    Entropy(#[source] SysError),
    /// The socket cannot be made.
    #[error("cannot make the socket of the daemon")]
    Socket(#[from] ServerError),
    /// The socket cannot be removed.
    #[error("cannot remove the socket of the daemon")]
    RemoveSocket(#[source] std::io::Error),
    /// The owner's token cannot be generated, written or removed; the daemon does not serve without it.
    #[error("cannot maintain the owner's control token")]
    OwnerToken(#[source] TokenError),
    /// A task that writes or removes the owner's token ends without a result.
    #[error("the task of the owner's control token did not finish")]
    OwnerTokenTask(#[source] JoinError),
    /// A configured supervisor's token cannot be generated or written; the daemon does not serve without it.
    #[error("cannot maintain a configured supervisor's control token")]
    SupervisorToken(#[source] TokenError),
    /// A task that writes the supervisors' tokens ends without a result.
    #[error("the task of the supervisors' control tokens did not finish")]
    SupervisorTokenTask(#[source] JoinError),
    /// The owner of the state stopped with an error.
    #[error("the owner of the state stopped")]
    Owner(#[from] OwnerError),
    /// The socket server or the notifier failed.
    #[error("a task of the daemon (the socket server or the notifier) failed")]
    Join(#[source] JoinError),
    /// The daemon's executable cannot be resolved.
    #[error("cannot resolve the daemon executable")]
    Executable(#[from] ExecutableError),
}

/// Why the executable directory of the daemon cannot be determined.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ExecutableError {
    /// The current executable cannot be determined.
    #[error("cannot determine the executable of the daemon")]
    Current(#[source] std::io::Error),
    /// The executable path cannot be canonicalized.
    #[error("cannot canonicalize the daemon executable path {path:?}")]
    Canonicalize {
        /// The executable path returned by `current_exe` before canonicalization.
        path: PathBuf,
        /// The I/O error encountered while canonicalizing.
        #[source]
        source: std::io::Error,
    },
    /// The executable path has no parent directory.
    #[error("the daemon executable path {path:?} has no parent directory")]
    NoParent {
        /// The canonicalized executable path without a parent directory.
        path: PathBuf,
    },
    /// The directory path is not a valid absolute path.
    #[error("the daemon executable directory {path:?} is not valid")]
    InvalidPath {
        /// The parent directory path of the canonical executable.
        path: PathBuf,
        /// The rule violation if the path is not valid UTF-8 or not an absolute path.
        source: Option<agent_core::config::InvalidValue>,
    },
}

/// Resolves the canonical directory of the current executable.
///
/// # Errors
/// [`ExecutableError`] if the executable cannot be found, canonicalized, or its parent is not a valid absolute path.
pub(crate) fn resolve_agent_binary_dir() -> Result<AbsolutePath, ExecutableError> {
    resolve_agent_binary_dir_from(std::env::current_exe)
}

/// Resolves the canonical directory of the executable returned by `current_exe`.
pub(crate) fn resolve_agent_binary_dir_from(
    current_exe: impl FnOnce() -> std::io::Result<PathBuf>,
) -> Result<AbsolutePath, ExecutableError> {
    let exe = current_exe().map_err(ExecutableError::Current)?;
    let canonical = exe.canonicalize().map_err(|source| ExecutableError::Canonicalize {
        path: exe.clone(),
        source,
    })?;
    let parent = canonical.parent().ok_or_else(|| ExecutableError::NoParent {
        path: canonical.clone(),
    })?;
    let text = parent.to_str().ok_or_else(|| ExecutableError::InvalidPath {
        path: parent.to_path_buf(),
        source: None,
    })?;
    AbsolutePath::from_str(text).map_err(|source| ExecutableError::InvalidPath {
        path: parent.to_path_buf(),
        source: Some(source),
    })
}

/// Where the daemon looks for what belongs to the user it runs as, read from the environment once at its start.
#[derive(Debug, Clone)]
pub(crate) struct Surroundings {
    /// The home directory of the user, where the VS Code servers keep their directories; `None` when it is not known.
    pub(crate) user_home: Option<PathBuf>,
    /// The runtime directory of the user's session, where VS Code puts the sockets of its windows.
    pub(crate) runtime_dir: PathBuf,
    /// Another directory that may hold sockets of windows.
    pub(crate) fallback_dir: PathBuf,
    /// The measure of free disk space of the file system of the home; the system measure in a running daemon.
    pub(crate) free_space: agent_runtime::disk::SharedFreeSpace,
    /// The latest completed commit-reminder worktree look time per task.
    pub(crate) commit_looks: CommitLooks,
}

impl Surroundings {
    /// The surroundings of this process: `HOME`, and `XDG_RUNTIME_DIR` or else `/run/user/<uid>`, then `/tmp`.
    pub(crate) fn from_process() -> Self {
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(
            || PathBuf::from(format!("/run/user/{}", rustix::process::getuid().as_raw())),
            PathBuf::from,
        );
        Self {
            user_home: std::env::var_os("HOME").map(PathBuf::from),
            runtime_dir,
            fallback_dir: PathBuf::from("/tmp"),
            free_space: agent_runtime::disk::SharedFreeSpace::system(),
            commit_looks: CommitLooks::new(),
        }
    }
}

/// Runs the daemon until `shutdown` is cancelled, in the surroundings of this process.
///
/// # Errors
/// [`DaemonError`].
#[cfg(test)]
pub(crate) async fn run(setup: DaemonSetup, shutdown: CancellationToken) -> Result<(), DaemonError> {
    // Tests never measure the disk of the machine they run on: the fake space is far above both limits.
    let free_space = agent_runtime::disk::FakeFreeSpace::new(200 * agent_runtime::disk::GIBIBYTE);
    let surroundings = Surroundings {
        free_space: agent_runtime::disk::SharedFreeSpace::new(free_space),
        ..Surroundings::from_process()
    };
    run_in(setup, surroundings, shutdown).await
}

/// Runs the daemon with the explicitly installed process logging layer.
pub(crate) async fn run_with_log_layer(
    setup: DaemonSetup,
    shutdown: CancellationToken,
    log_layer: HistoryLayer,
) -> Result<(), DaemonError> {
    let rng = StdRng::try_from_rng(&mut SysRng).map_err(DaemonError::Entropy)?;
    run_with_rng_and_log_layer(setup, Surroundings::from_process(), rng, shutdown, Some(log_layer)).await
}

/// Runs the daemon until `shutdown` is cancelled, in `surroundings`.
///
/// # Errors
/// [`DaemonError`].
#[cfg(test)]
pub(crate) async fn run_in(
    setup: DaemonSetup,
    surroundings: Surroundings,
    shutdown: CancellationToken,
) -> Result<(), DaemonError> {
    let rng = StdRng::try_from_rng(&mut SysRng).map_err(DaemonError::Entropy)?;
    run_with_rng_and_log_layer(setup, surroundings, rng, shutdown, None).await
}

/// Runs the daemon with the caller's random source for team selection and identifiers.
///
/// # Errors
/// [`DaemonError`].
#[cfg(test)]
pub(crate) async fn run_with_rng(
    setup: DaemonSetup,
    surroundings: Surroundings,
    rng: StdRng,
    shutdown: CancellationToken,
) -> Result<(), DaemonError> {
    run_with_rng_and_log_layer(setup, surroundings, rng, shutdown, None).await
}

/// The prompt catalogs, rules, and pull requests of the daemon.
struct DaemonTexts {
    /// The harness prompts for run instructions and lifecycle.
    texts: Arc<HarnessPrompts>,
    /// The team prompts for lead and member coordination.
    team_texts: Arc<TeamPrompts>,
    /// The question prompts for human interactions.
    question_texts: Arc<QuestionsPrompts>,
    /// The pull request review and autopilot prompts, if enabled.
    pulls: Option<Pulls>,
    /// The prompt loader for developer and reviewer rules.
    rules: Arc<PromptLoader>,
}

/// Loads the prompt catalogs, rules, and pull request reviewer prompts for the daemon.
///
/// # Errors
/// Returns [`DaemonError::Prompts`] if loading prompt catalogs or rules fails.
/// Returns [`DaemonError::Pulls`] if initializing pull request prompts fails.
async fn load_daemon_texts(
    setup: &DaemonSetup,
    settings: &Settings,
    project_rules: &ProjectRuleFiles,
) -> Result<DaemonTexts, DaemonError> {
    let language = settings.config.language().clone();
    let texts = Arc::new(HarnessPrompts::load(&setup.prompts_dir, &language).await?);
    let team_texts = Arc::new(TeamPrompts::load(&setup.prompts_dir, &language).await?);
    let question_texts = Arc::new(QuestionsPrompts::load(&setup.prompts_dir, &language).await?);
    let autopilot_texts = Arc::new(AutopilotPrompts::load(&setup.prompts_dir, &language).await?);
    let checks_texts = Arc::new(ChecksPrompts::load(&setup.prompts_dir, &language).await?);
    let pulls = Pulls::new(autopilot_texts, checks_texts, settings)?;
    let rules = Arc::new(
        PromptLoader::load(&setup.prompts_dir, &language)
            .await?
            .with_project_rules(project_rules),
    );
    Ok(DaemonTexts {
        texts,
        team_texts,
        question_texts,
        pulls,
        rules,
    })
}

/// Opens the state store of the home. A home already held by another daemon is reported as such, not as an I/O error.
async fn open_store(home: &Home) -> Result<Arc<StateStore>, DaemonError> {
    match StateStore::open(home.clone()).await {
        Ok(store) => Ok(Arc::new(store)),
        Err(StoreError::HomeLocked { path }) => Err(DaemonError::AlreadyRunning { path }),
        Err(error) => Err(error.into()),
    }
}

/// The directory of the agent binary the daemon runs: the one the setup gives (tests), or the one next to this executable.
fn binary_dir_of_setup(configured: Option<AbsolutePath>) -> Result<AbsolutePath, DaemonError> {
    match configured {
        Some(dir) => Ok(dir),
        None => Ok(resolve_agent_binary_dir()?),
    }
}

/// The timings of a daemon: the ones the setup gives (tests), or the defaults with the watchdog of the configuration.
fn configured_timings(configured: Option<Timings>, settings: &Settings) -> Timings {
    configured.unwrap_or_else(|| Timings {
        tick: TICK,
        run: RunTimings::from_config(settings.config.watchdog()),
    })
}

/// Builds the gate that every request passes before its dispatch: the owner's token is always accepted, and a missing
/// token is refused only when `[control] require_token` is set.
fn access_gate(
    settings: &Settings,
    owner_token: ControlToken,
    run_tokens: RunTokens,
    supervisor_tokens: BTreeMap<SupervisorName, ControlToken>,
) -> Arc<access::AccessGate> {
    let requirement = if settings.config.control().require_token() {
        TokenRequirement::Required
    } else {
        TokenRequirement::Optional
    };
    // Every token of this start belongs to a configured supervisor, so each one finds its permissions; a supervisor
    // without a configured entry would get none, which refuses every command but the reads.
    let supervisors = supervisor_tokens
        .into_iter()
        .map(|(name, token)| {
            let permissions = settings
                .config
                .supervisors()
                .get(&name)
                .map(|configured| configured.permissions.clone())
                .unwrap_or_default();
            (name, access::SupervisorAccess { token, permissions })
        })
        .collect();
    Arc::new(access::AccessGate::new(
        owner_token,
        requirement,
        run_tokens,
        supervisors,
    ))
}

/// The mode of the daemon's configuration copy: only its owner reads it, like the secrets file.
const RUN_CONFIG_MODE: u32 = 0o600;

/// Writes the exact `agents.toml` text the daemon parsed to `run-config/agents.toml`, creating the directory when it
/// is missing, so in-run commands read the configuration the daemon runs with.
async fn write_run_config_copy(home: &Home, text: &str) -> Result<(), DaemonError> {
    let directory = home.run_config_dir();
    if let Err(source) = tokio::fs::create_dir_all(&directory).await {
        return Err(DaemonError::RunConfigDir {
            path: directory,
            source,
        });
    }
    let path = home.run_config_file();
    replace_text_file(&path, text, RUN_CONFIG_MODE)
        .await
        .map_err(|source| DaemonError::RunConfigCopy { path, source })
}

/// Writes the exact rules-file texts the daemon parsed to `run-config/rules/<repo>.toml`, creating the directory
/// when it is missing, and removes copies whose rules file is gone, so in-run commands read the rules the daemon runs
/// with.
async fn write_run_config_rules(home: &Home, rules: &BTreeMap<RepoName, String>) -> Result<(), DaemonError> {
    let directory = home.run_config_rules_dir();
    if let Err(source) = tokio::fs::create_dir_all(&directory).await {
        return Err(DaemonError::RunConfigDir {
            path: directory,
            source,
        });
    }
    let expected: BTreeSet<String> = rules.keys().map(|repo| format!("{repo}.toml")).collect();
    for (repo, text) in rules {
        let path = directory.join(format!("{repo}.toml"));
        replace_text_file(&path, text, RUN_CONFIG_MODE)
            .await
            .map_err(|source| DaemonError::RunConfigCopy { path, source })?;
    }
    let mut entries = tokio::fs::read_dir(&directory)
        .await
        .map_err(|source| DaemonError::RunConfigDir {
            path: directory.clone(),
            source,
        })?;
    while let Some(entry) = entries.next_entry().await.map_err(|source| DaemonError::RunConfigDir {
        path: directory.clone(),
        source,
    })? {
        let path = entry.path();
        let kind = entry.file_type().await.map_err(|source| DaemonError::RunConfigDir {
            path: path.clone(),
            source,
        })?;
        if kind.is_dir() {
            continue;
        }
        if path.extension() != Some(OsStr::new("toml")) {
            continue;
        }
        if path
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| expected.contains(name))
        {
            continue;
        }
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            // The copy vanished between listing the directory and removing it: nothing is left to remove.
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(DaemonError::RunConfigRemove { path, source }),
        }
    }
    Ok(())
}

/// Writes the named rules texts of the repositories to `run-config/rules/<repo>/<name>`, creating the directories when
/// they are missing, and removes named copies the configuration no longer names.
async fn write_run_config_project_rules(home: &Home, files: &ProjectRuleFiles) -> Result<(), DaemonError> {
    let directory = home.run_config_rules_dir();
    if let Err(source) = tokio::fs::create_dir_all(&directory).await {
        return Err(DaemonError::RunConfigDir {
            path: directory,
            source,
        });
    }
    let named = files.named_files();
    let expected: BTreeSet<(String, String)> = named
        .iter()
        .map(|(repo, name, _)| (repo.as_str().to_owned(), name.as_str().to_owned()))
        .collect();
    for (repo, name, text) in named {
        let repo_dir = directory.join(repo.as_str());
        if let Err(source) = tokio::fs::create_dir_all(&repo_dir).await {
            return Err(DaemonError::RunConfigDir { path: repo_dir, source });
        }
        let path = repo_dir.join(name.as_str());
        replace_text_file(&path, text, RUN_CONFIG_MODE)
            .await
            .map_err(|source| DaemonError::RunConfigCopy { path, source })?;
    }
    remove_stale_run_config_project_rules(&directory, &expected).await
}

/// Removes files below `run-config/rules/<repo>/` that are not in `expected`, and removes the directories left empty.
async fn remove_stale_run_config_project_rules(
    directory: &Path,
    expected: &BTreeSet<(String, String)>,
) -> Result<(), DaemonError> {
    let read_error = |path: &Path, source| DaemonError::RunConfigDir {
        path: path.to_path_buf(),
        source,
    };
    let mut entries = tokio::fs::read_dir(directory)
        .await
        .map_err(|source| read_error(directory, source))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|source| read_error(directory, source))?
    {
        let repo_dir = entry.path();
        let kind = entry
            .file_type()
            .await
            .map_err(|source| read_error(&repo_dir, source))?;
        if !kind.is_dir() {
            continue;
        }
        let Some(repo) = repo_dir.file_name().and_then(OsStr::to_str).map(str::to_owned) else {
            continue;
        };
        let mut children = tokio::fs::read_dir(&repo_dir)
            .await
            .map_err(|source| read_error(&repo_dir, source))?;
        while let Some(child) = children
            .next_entry()
            .await
            .map_err(|source| read_error(&repo_dir, source))?
        {
            let path = child.path();
            let Some(name) = path.file_name().and_then(OsStr::to_str).map(str::to_owned) else {
                continue;
            };
            if expected.contains(&(repo.clone(), name)) {
                continue;
            }
            let kind = child.file_type().await.map_err(|source| read_error(&path, source))?;
            if kind.is_dir() {
                continue;
            }
            match tokio::fs::remove_file(&path).await {
                Ok(()) => {}
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(DaemonError::RunConfigRemove { path, source }),
            }
        }
        match tokio::fs::remove_dir(&repo_dir).await {
            Ok(()) => {}
            Err(source)
                if matches!(
                    source.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(source) => {
                return Err(DaemonError::RunConfigRemove { path: repo_dir, source });
            }
        }
    }
    Ok(())
}

/// Runs the daemon with either the process-wide logging layer supplied by the command or a scoped test layer.
#[expect(
    clippy::too_many_lines,
    reason = "the start-up wires the gate service and its census queue in one place; the census adds seven lines"
)]
async fn run_with_rng_and_log_layer(
    setup: DaemonSetup,
    surroundings: Surroundings,
    rng: StdRng,
    shutdown: CancellationToken,
    installed_log_layer: Option<HistoryLayer>,
) -> Result<(), DaemonError> {
    let store = open_store(&setup.home).await?;
    let (loaded, config_text, rules, resources) = Settings::load_with_config_and_rules_text(&setup.home).await?;
    let project_rules = read_project_rule_files(&setup.home.rules_dir(), &loaded.config).await?;
    write_run_config_copy(&setup.home, &config_text).await?;
    write_run_config_rules(&setup.home, &rules).await?;
    write_run_config_project_rules(&setup.home, &project_rules).await?;
    let settings = Arc::new(loaded);
    let log_layer = daemon_log_layer(&settings, &setup, installed_log_layer);
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(log_layer.clone()).into();
    let daemon_texts = load_daemon_texts(&setup, &settings, &project_rules).await?;
    let bus = make_bus(&setup.home, &settings);
    let state = store.load().await?;
    let timings = configured_timings(setup.timings, &settings);
    let opened = history::open(&settings, &setup.home)
        .with_subscriber(dispatch.clone())
        .await;
    log_layer.attach_history(opened.history.clone());
    warn_agent_stage_checks(&settings.config, &dispatch);
    let agent_binary_dir = binary_dir_of_setup(setup.agent_binary_dir.clone())?;
    let (owner_token, run_tokens, supervisor_tokens) = control_credentials(&log_layer, settings.config.supervisors())?;
    let access = access_gate(
        &settings,
        owner_token.clone(),
        run_tokens.clone(),
        supervisor_tokens.clone(),
    );
    let task_git = agent_runtime::git::task::TaskGit::from_settings(store.home().clone(), &settings);
    let notifier = Notifier::from_config(settings.config.notifications(), store.home(), &settings.secrets);
    let cgroup_tree = setup_run_limits(
        &RunLimitsContext {
            home: store.home(),
            clock: &setup.clock,
            notifier: &notifier,
            texts: &daemon_texts.texts,
            dispatch: &dispatch,
        },
        settings.config.limits().run_limits(),
    )
    .await;
    let engine = build_run_engine(
        (&store, &daemon_texts, &settings, &setup),
        timings.run,
        agent_binary_dir.clone(),
        opened.history.clone(),
        run_tokens.clone(),
        task_git.clone(),
        cgroup_tree,
    );
    // The token is written before the socket is bound: a client that finds the socket must find the token too. A daemon
    // that fails to bind leaves the file behind; no daemon listens then, and the next start replaces it.
    write_owner_token(setup.home.root().to_path_buf(), owner_token.clone()).await?;
    write_supervisor_token_files(setup.home.root().to_path_buf(), supervisor_tokens.clone()).await?;
    recover_run_tokens(setup.home.root().to_path_buf()).await;
    clear_stale_run_cgroup_markers(store.home(), &dispatch).await;
    // A device that cannot be read is logged and never stops the start: its resource is unusable until the path exists.
    let unusable = resources::check_devices(&resources, &dispatch).await;
    let board = Arc::new(resources::Board::new(resources::limits_of(&resources), unusable));
    let listener = server::bind(&setup.home).await?;
    let supervisor_listener = if settings.config.supervisors().is_empty() {
        server::remove_supervisor(&setup.home)
            .await
            .map_err(DaemonError::RemoveSocket)?;
        None
    } else {
        Some(server::bind_supervisor(&setup.home).await?)
    };

    let (inbox, requests) = mpsc::channel(INBOX);
    let (notices, deliveries) = mpsc::channel(notifier::QUEUE);
    let (events, _unused) = broadcast::channel(EVENT_BACKLOG);
    let (gates, gate_jobs) = gate::GateQueue::new();
    let (gates, own_gate_jobs) = gates.with_merge_lane();
    let (gates, stage_jobs) = gates.with_stage_lane();
    let mut sides: JoinSet<()> = JoinSet::new();
    let serving = shutdown.clone();
    // The side tasks are scoped, not only polled with the subscriber: one that is still going when the daemon ends is
    // dropped with it, and its spans close in the registry that made them.
    if let Some(supervisor_listener) = supervisor_listener {
        sides.spawn(Scoped::new(
            server::serve_gated(
                supervisor_listener,
                inbox.clone(),
                Arc::clone(&access),
                Listener::Supervisor,
                Arc::clone(&board),
                serving.clone(),
            ),
            dispatch.clone(),
        ));
    }
    sides.spawn(Scoped::new(
        server::serve_gated(listener, inbox, Arc::clone(&access), Listener::Control, board, serving),
        dispatch.clone(),
    ));
    let emergency_notifier = notifier.clone();
    sides.spawn(Scoped::new(
        notifier::run(deliveries, notifier, opened.history.clone()),
        dispatch.clone(),
    ));
    let opens = start_opener(&mut sides, &settings, &surroundings, &dispatch);
    let gate_parts = gate::GateParts {
        store: Arc::clone(&store),
        clock: setup.clock.clone(),
        events: events.clone(),
        agent_binary_dir,
        agent_path: settings.config.binaries().agent_path.clone(),
        stop_grace: timings.run.stop_grace,
        lock_wait_limit: gate::LOCK_WAIT_LIMIT,
    };
    let (census, census_jobs) = gate::CensusQueue::new();
    let gate_service = gate::run_lanes(
        gate::GateLanes {
            jobs: gate_jobs,
            merge: own_gate_jobs,
        },
        census_jobs,
        gate_parts,
        gate::ServiceSupport {
            history: opened.history.clone(),
            task_git: task_git.clone(),
            texts: Some(Arc::clone(&daemon_texts.texts)),
            stage_jobs,
        },
        gate::GateConfiguration::from(&settings.config),
        shutdown.clone(),
    );
    sides.spawn(Scoped::new(gate_service, dispatch.clone()));

    let owner = Owner::new(
        OwnerParts {
            store,
            state,
            settings,
            texts: daemon_texts.texts,
            team_texts: daemon_texts.team_texts,
            question_texts: daemon_texts.question_texts,
            rules: daemon_texts.rules,
            bus,
            opens,
            engine,
            clock: setup.clock.clone(),
            rng,
            notices,
            events,
            zone: setup.zone,
            tick: timings.tick,
            notifier: emergency_notifier,
            free_space: surroundings.free_space.clone(),
        },
        shutdown.clone(),
    )
    .with_gate(gates.with_census(census))
    .with_history(opened.history.clone())
    .with_task_git(task_git)
    .with_commit_looks(surroundings.commit_looks.clone());
    let owner = attach_pulls(owner, daemon_texts.pulls, &dispatch);
    log_start(&setup.home, &dispatch);
    let owned_end = Scoped::new(owner.run(requests), dispatch.clone()).await;
    // Whatever ended the owner, the rest of the daemon ends with it.
    shutdown.cancel();
    let failure = join_sides(&mut sides, &dispatch).await;
    log_stop(owned_end.as_ref().err(), failure.as_ref(), &dispatch);
    // Everything that records has ended.
    log_layer.detach_history();
    history::close(opened.writer).await;
    server::remove(&setup.home).await.map_err(DaemonError::RemoveSocket)?;
    server::remove_supervisor(&setup.home)
        .await
        .map_err(DaemonError::RemoveSocket)?;
    let owner_removed = remove_owner_token(setup.home.root().to_path_buf()).await;
    owned_end?;
    failure.map_or(Ok(()), Err)?;
    owner_removed
}

/// Builds the daemon's run engine sharing `task_git`, `run_tokens`, and `history`.
fn build_run_engine(
    (store, daemon_texts, settings, setup): (&Arc<StateStore>, &DaemonTexts, &Settings, &DaemonSetup),
    timings: agent_runtime::run::RunTimings,
    agent_binary_dir: AbsolutePath,
    history: agent_runtime::history::History,
    run_tokens: RunTokens,
    task_git: agent_runtime::git::task::TaskGit,
    cgroup_tree: Option<Arc<agent_runtime::cgroup::CgroupTree>>,
) -> RunEngine {
    let mut engine = RunEngine::new(EngineParts {
        store: Arc::clone(store),
        texts: Arc::clone(&daemon_texts.texts),
        config: Arc::new(settings.config.clone()),
        secrets: Arc::new(settings.secrets.clone()),
        supervisor: Supervisor::new(MAX_RUNS),
        clock: setup.clock.clone(),
        local_offset: setup.local_offset,
        timings,
        agent_binary_dir,
    })
    .with_history(history)
    .with_control_tokens(run_tokens)
    .with_prompts_dir(setup.prompts_dir.clone())
    .with_task_git(task_git);
    if let Some(tree) = cgroup_tree {
        engine = engine.with_cgroup_tree(tree);
    }
    engine
}

/// Borrowed daemon services needed to set up per-run cgroup limits and report the outcome.
struct RunLimitsContext<'a> {
    /// Home directory holding `run-limits-status` and task markers.
    home: &'a Home,
    /// Clock used to timestamp notifications.
    clock: &'a SharedClock,
    /// Notifier used to emit the once-per-start not-applied notice.
    notifier: &'a Notifier,
    /// Prompt catalog used to render the not-applied notice.
    texts: &'a agent_runtime::harness_prompts::HarnessPrompts,
    /// Tracing dispatcher for daemon log events.
    dispatch: &'a tracing::Dispatch,
}

/// Logs a cgroup status/marker filesystem error under `dispatch` as [`LogEvent::RunCgroupFailed`].
fn log_cgroup_path_failed(dispatch: &tracing::Dispatch, path: &Path, err: &impl std::fmt::Display, msg: &str) {
    tracing::dispatcher::with_default(dispatch, || {
        tracing::warn!(
            event = LogEvent::RunCgroupFailed.as_str(),
            path = %path.display(),
            error = %err,
            "{msg}"
        );
    });
}

/// Logs a run-limits notification failure under `dispatch` as [`LogEvent::NotificationFailed`].
fn log_notification_failed(dispatch: &tracing::Dispatch, error: &dyn std::error::Error, message: &str) {
    tracing::dispatcher::with_default(dispatch, || {
        tracing::error!(
            event = LogEvent::NotificationFailed.as_str(),
            error = %error_chain(error),
            "{message}"
        );
    });
}

/// Sets up per-run cgroup limits at daemon startup when any `[limits] run_*` key is non-zero.
async fn setup_run_limits(
    ctx: &RunLimitsContext<'_>,
    limits: agent_core::cgroup::RunLimits,
) -> Option<Arc<agent_runtime::cgroup::CgroupTree>> {
    if limits.is_empty() {
        let path = ctx.home.run_limits_status_file();
        if let Err(error) = tokio::fs::remove_file(&path).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log_cgroup_path_failed(
                ctx.dispatch,
                &path,
                &error,
                "failed to clear stale run-limits-status file",
            );
        }
        return None;
    }
    let base = match tokio::task::spawn_blocking(agent_runtime::cgroup::daemon_cgroup_base).await {
        Ok(Ok(base)) => base,
        Ok(Err(error)) => {
            record_run_limits_not_applied(ctx, limits, &error_chain(&error)).await;
            return None;
        }
        Err(error) => {
            record_run_limits_not_applied(ctx, limits, &error_chain(&error)).await;
            return None;
        }
    };
    apply_run_limits_on_base(ctx, base, std::process::id(), limits).await
}

/// Sets up per-run cgroup limits under `base`, recording the outcome in `run-limits-status`, logs, and notifications.
async fn apply_run_limits_on_base(
    ctx: &RunLimitsContext<'_>,
    base: PathBuf,
    self_pid: u32,
    limits: agent_core::cgroup::RunLimits,
) -> Option<Arc<agent_runtime::cgroup::CgroupTree>> {
    let outcome = tokio::task::spawn_blocking(move || agent_runtime::cgroup::setup_tree(&base, self_pid, limits)).await;
    match outcome {
        Ok(agent_runtime::cgroup::SetupOutcome::Applied(tree)) => {
            let summary = limits.summary();
            let line = format!("run limits: {summary} (applied: {})\n", tree.base().display());
            write_run_limits_status(ctx.home, &line, ctx.dispatch).await;
            tracing::dispatcher::with_default(ctx.dispatch, || {
                tracing::info!(
                    event = LogEvent::RunLimitsApplied.as_str(),
                    base = %tree.base().display(),
                    limits = %summary,
                    "run limits applied"
                );
            });
            Some(Arc::new(tree))
        }
        Ok(agent_runtime::cgroup::SetupOutcome::NotApplied(error)) => {
            record_run_limits_not_applied(ctx, limits, &error_chain(&error)).await;
            None
        }
        Err(error) => {
            record_run_limits_not_applied(ctx, limits, &error_chain(&error)).await;
            None
        }
    }
}

/// Removes stale `tasks/*/run-cgroup` markers left behind by a previous daemon crash.
async fn clear_stale_run_cgroup_markers(home: &Home, dispatch: &tracing::Dispatch) {
    let tasks_dir = home.tasks_dir();
    let mut entries = match tokio::fs::read_dir(&tasks_dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            log_cgroup_path_failed(dispatch, &tasks_dir, &error, "failed to read tasks directory");
            return;
        }
    };
    loop {
        match entries.next_entry().await {
            Ok(Some(entry)) => {
                let marker = entry.path().join(agent_runtime::store::TASK_RUN_CGROUP_FILE);
                if let Err(error) = tokio::fs::remove_file(&marker).await
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    log_cgroup_path_failed(dispatch, &marker, &error, "failed to clear stale run-cgroup marker");
                }
            }
            Ok(None) => break,
            Err(error) => {
                log_cgroup_path_failed(dispatch, &tasks_dir, &error, "failed to iterate tasks directory");
                break;
            }
        }
    }
}

/// Writes `line` to `home.run_limits_status_file()`, logging any I/O failure under `dispatch`.
async fn write_run_limits_status(home: &Home, line: &str, dispatch: &tracing::Dispatch) {
    let path = home.run_limits_status_file();
    if let Err(error) = replace_text_file(&path, line, 0o600).await {
        log_cgroup_path_failed(
            dispatch,
            &path,
            &error_chain(&error),
            "failed to write run-limits-status file",
        );
    }
}

/// Records `run limits: not applied (<reason>)` in status, logs once, and sends one notification per daemon start.
async fn record_run_limits_not_applied(
    ctx: &RunLimitsContext<'_>,
    limits: agent_core::cgroup::RunLimits,
    reason: &str,
) {
    let summary = limits.summary();
    let status_line = format!("run limits: not applied ({reason})");
    write_run_limits_status(ctx.home, &format!("{status_line}\n"), ctx.dispatch).await;
    tracing::dispatcher::with_default(ctx.dispatch, || {
        tracing::warn!(
            event = LogEvent::RunLimitsNotApplied.as_str(),
            limits = %summary,
            reason = %reason,
            "{status_line}"
        );
    });
    let values = match agent_core::prompt::Variables::new()
        .with("reason", reason.to_owned())
        .and_then(|v| v.with("limits", summary.clone()))
    {
        Ok(values) => values,
        Err(error) => {
            log_notification_failed(ctx.dispatch, &error, "cannot build run limits notification values");
            return;
        }
    };
    let rendered = match ctx
        .texts
        .render(agent_core::prompt::HarnessPrompt::NoticeRunLimitsNotApplied, &values)
    {
        Ok(rendered) => rendered,
        Err(error) => {
            log_notification_failed(ctx.dispatch, &error, "cannot render run limits notification");
            return;
        }
    };
    let mut split = rendered.splitn(2, '\n');
    let title = split.next().unwrap_or_default().trim();
    let body = split.next().unwrap_or_default().trim();
    let notification = match agent_runtime::notify::Notification::new(title, body) {
        Ok(notification) => notification,
        Err(error) => {
            log_notification_failed(ctx.dispatch, &error, "cannot build run limits notification");
            return;
        }
    };
    let now = match agent_core::state::Timestamp::now(ctx.clock) {
        Ok(now) => now,
        Err(error) => {
            log_notification_failed(ctx.dispatch, &error, "cannot time run limits notification");
            return;
        }
    };
    match ctx.notifier.notify(now, &notification).await {
        Ok(file) => {
            tracing::dispatcher::with_default(ctx.dispatch, || {
                tracing::info!(
                    event = LogEvent::NotificationSent.as_str(),
                    file = %file.display(),
                    "run limits notification written"
                );
            });
        }
        Err(error) => log_notification_failed(ctx.dispatch, &error, "cannot deliver run limits notification"),
    }
}

/// Configures the installed process layer, or creates the isolated layer used by daemon tests.
fn daemon_log_layer(settings: &Settings, setup: &DaemonSetup, installed: Option<HistoryLayer>) -> HistoryLayer {
    let layer = installed.unwrap_or_else(|| {
        HistoryLayer::deferred(
            settings.config.log().level,
            setup.clock.clone(),
            settings.secrets.clone(),
        )
    });
    layer.configure(
        settings.config.log().level,
        setup.clock.clone(),
        settings.secrets.clone(),
    );
    layer.configure_calls(*settings.config.log());
    layer
}

/// Attaches `pulls` to `owner`, or logs under `dispatch` that the home has no GitHub token.
fn attach_pulls(owner: Owner, pulls: Option<Pulls>, dispatch: &tracing::Dispatch) -> Owner {
    if let Some(pulls) = pulls {
        owner.with_pulls(pulls)
    } else {
        tracing::dispatcher::with_default(dispatch, || {
            tracing::warn!(
                event = agent_core::log::LogEvent::GithubCallFailed.as_str(),
                "the home has no GitHub token (github_token in secrets.toml): no pull request is opened"
            );
        });
        owner
    }
}

/// Waits for every background task in `sides` to finish and returns the first join error, if any.
async fn join_sides(sides: &mut JoinSet<()>, dispatch: &tracing::Dispatch) -> Option<DaemonError> {
    let mut failure = None;
    while let Some(joined) = sides.join_next().await {
        if let Err(source) = joined {
            tracing::dispatcher::with_default(dispatch, || {
                tracing::error!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    error = %error_chain(&source),
                    "a task of the daemon failed"
                );
            });
            failure.get_or_insert(DaemonError::Join(source));
        }
    }
    failure
}

/// Logs under `dispatch` that the daemon of `home` starts: its state, its history and its socket are open.
fn log_start(home: &Home, dispatch: &tracing::Dispatch) {
    tracing::dispatcher::with_default(dispatch, || {
        tracing::info!(
            event = LogEvent::DaemonStarted.as_str(),
            home = %home.root().display(),
            "the daemon starts"
        );
    });
}

/// Logs under `dispatch`, once per agent stage check of `config`'s repositories, that the check is read and validated
/// at start but not run yet: the stage lanes leave it out of every stage job.
fn warn_agent_stage_checks(config: &Config, dispatch: &tracing::Dispatch) {
    tracing::dispatcher::with_default(dispatch, || {
        for repo in config.repo_names() {
            let Some(repo_config) = config.repo(repo) else {
                continue;
            };
            for (stage, checks) in repo_config.stages().iter() {
                for check in checks {
                    if !check.is_agent() {
                        continue;
                    }
                    tracing::warn!(
                        event = LogEvent::RulesEntryIgnored.as_str(),
                        repo = %repo,
                        stage = stage.as_str(),
                        check = check.name().as_str(),
                        "ignoring an agent stage check: agent checks are not run yet"
                    );
                }
            }
        }
    });
}

/// Logs under `dispatch` how the daemon stops: the error that ended its owner, if one did, and then `daemon_stopped` with
/// its outcome, the last record of the history. The errors are returned all the same, for the exit status.
fn log_stop(owner: Option<&OwnerError>, side: Option<&DaemonError>, dispatch: &tracing::Dispatch) {
    tracing::dispatcher::with_default(dispatch, || {
        if let Some(error) = owner {
            tracing::error!(
                event = LogEvent::DaemonTaskFailed.as_str(),
                error = %error_chain(error),
                "the owner of the state failed: the daemon stops"
            );
        }
        let outcome = if owner.is_some() || side.is_some() {
            "failed"
        } else {
            "requested"
        };
        tracing::info!(event = LogEvent::DaemonStopped.as_str(), outcome, "the daemon stops");
    });
}

/// How long one command of the bus may take before the owner gives up on it: the bus holds its lock for the length of
/// one operation, so a command that takes longer is stuck.
const BUS_TIMEOUT: Duration = Duration::from_secs(15);

/// The bus of the home, run with the program the configuration names.
fn make_bus(home: &Home, settings: &Settings) -> AgentBus {
    AgentBus::new(
        settings.config.binaries().agentbus.clone(),
        home.absolute_root().clone(),
    )
    .with_timeout(BUS_TIMEOUT)
}

/// Starts the opener of questions files among `sides` when the configuration asks for it; the channel to it is returned.
fn start_opener(
    sides: &mut JoinSet<()>,
    settings: &Settings,
    surroundings: &Surroundings,
    dispatch: &tracing::Dispatch,
) -> Option<mpsc::Sender<PathBuf>> {
    match settings.config.questions().open {
        OpenQuestions::Off => None,
        OpenQuestions::Vscode => {
            let (opens, files) = mpsc::channel(opener::QUEUE);
            sides.spawn(Scoped::new(
                opener::run(files, vscode_opener(settings, surroundings)),
                dispatch.clone(),
            ));
            Some(opens)
        }
    }
}

/// The directories of the VS Code servers a home user has, under the home directory: the usual three.
const VSCODE_SERVER_DIRS: [&str; 3] = [".vscode-server", ".vscode-server-insiders", ".cursor-server"];

/// The opener of questions files: the servers the configuration names, else the usual ones in the home of the user.
fn vscode_opener(settings: &Settings, surroundings: &Surroundings) -> VscodeOpener {
    let configured = &settings.config.questions().vscode_server_dirs;
    let server_dirs: Vec<PathBuf> = if configured.is_empty() {
        surroundings
            .user_home
            .iter()
            .flat_map(|home| VSCODE_SERVER_DIRS.iter().map(move |dir| home.join(dir)))
            .collect()
    } else {
        configured.iter().map(|dir| dir.as_path().to_path_buf()).collect()
    };
    VscodeOpener::new(
        server_dirs,
        SocketDirs {
            runtime: surroundings.runtime_dir.clone(),
            fallback: surroundings.fallback_dir.clone(),
        },
    )
}

/// Writes the owner's token into `home` on a blocking thread, before the socket serves a request.
async fn write_owner_token(home: PathBuf, token: ControlToken) -> Result<(), DaemonError> {
    tokio::task::spawn_blocking(move || write_owner(&home, &token))
        .await
        .map_err(DaemonError::OwnerTokenTask)?
        .map_err(DaemonError::OwnerToken)
}

/// Cleans the runs that a dead daemon left: the token of each is replaced in its files and its token file is removed.
/// Best-effort: a failure is logged where it happens, and the daemon starts anyway; a token file that stayed is tried
/// again at the next start.
async fn recover_run_tokens(home: PathBuf) {
    let recovered = tokio::task::spawn_blocking(move || agent_runtime::control_tokens::recover_run_tokens(&home)).await;
    match recovered {
        // Each run that could not be cleaned was logged with its cause where the cleaning failed.
        Ok(Ok(_runs)) => {}
        Ok(Err(error)) => tracing::warn!(
            event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
            error = %error,
            "the run tokens of an earlier daemon could not be listed: they are left for the next start"
        ),
        Err(error) => tracing::warn!(
            event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
            error = %error,
            "the run tokens of an earlier daemon could not be cleaned: the cleaning task failed"
        ),
    }
}

/// Removes the owner's token from `home` on a blocking thread, once the socket has stopped serving.
async fn remove_owner_token(home: PathBuf) -> Result<(), DaemonError> {
    tokio::task::spawn_blocking(move || remove_owner(&home))
        .await
        .map_err(DaemonError::OwnerTokenTask)?
        .map_err(DaemonError::OwnerToken)
}

/// Writes the configured supervisors' tokens into `home` on a blocking thread, before the supervisor socket serves a
/// request.
async fn write_supervisor_token_files(
    home: PathBuf,
    tokens: BTreeMap<SupervisorName, ControlToken>,
) -> Result<(), DaemonError> {
    tokio::task::spawn_blocking(move || write_supervisor_tokens(&home, &tokens))
        .await
        .map_err(DaemonError::SupervisorTokenTask)?
        .map_err(DaemonError::SupervisorToken)
}

/// Makes the owner's token, the configured supervisors' tokens and the registry of the runs' tokens, and gives the
/// secrets they make to the log layer, so that the history and the log redact them; the layer is already attached to
/// the history and takes the same set.
fn control_credentials(
    log_layer: &HistoryLayer,
    supervisors: &BTreeMap<SupervisorName, agent_core::config::SupervisorConfig>,
) -> Result<(ControlToken, RunTokens, BTreeMap<SupervisorName, ControlToken>), DaemonError> {
    let owner = crate::control_tokens::generate().map_err(DaemonError::OwnerToken)?;
    let secrets = RuntimeSecrets::default();
    secrets.register(&owner);
    let mut supervisor_tokens = BTreeMap::new();
    for name in supervisors.keys() {
        let token = crate::control_tokens::generate().map_err(DaemonError::SupervisorToken)?;
        secrets.register(&token);
        supervisor_tokens.insert(name.clone(), token);
    }
    log_layer.use_runtime_secrets(secrets.clone());
    let runs = RunTokens::new(crate::control_tokens::generate, secrets);
    Ok((owner, runs, supervisor_tokens))
}
