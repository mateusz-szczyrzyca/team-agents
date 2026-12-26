//! Making a run ready to start: its request, its files, its process.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::cli::{OutputParser, RunMode, RunRequest};
use agent_core::config::{
    AbsolutePath, AccountName, AgentAccess, CommitGuard, EnvName, EnvValue, PublicationMode, RepoName, Secret,
};
use agent_core::ids::TaskId;
use agent_core::log::{GuardOff, LogEvent};
use agent_core::prompt::{HarnessPrompt, Variables};

use super::{EngineParts, ExcludeCause, MAX_PROMPT_ARGUMENT_BYTES, RunError, RunJob, SandboxRunContext};
use crate::cli::adapter_for;
use crate::commit_guard::hooks::{HooksError, install_hooks};
use crate::git::{CommitIdentity, Git};
use crate::process::{ProcessSpec, error_chain};
use crate::store::{HOME_VARIABLE, PROMPTS_DIR_VARIABLE, StateStore};
use tokio::io::AsyncWriteExt;

mod github_access;
mod packed_refs;
mod sandbox;

/// The file of a run's standard output, in its directory.
pub(super) const STDOUT_FILE: &str = "out.jsonl";

/// The file of a run's standard error, in its directory.
pub(super) const STDERR_FILE: &str = "err.log";

/// The file a prompt too long for a command line is written to, in the run's directory.
const PROMPT_FILE: &str = "prompt.md";

/// The directory of a run, in its run directory, that holds the hooks its `git` is pointed at.
const HOOKS_DIR: &str = "hooks";

/// The program the hook runs: the executable of the harness, which sits in the directory of the agents' `PATH`.
const AGENT_PROGRAM: &str = "agent";

/// The permission bits that make a file executable by its owner, its group or others.
const EXECUTE_BITS: u32 = 0o111;

/// The permission bits of a file written for a run: readable and writable by the owner only.
const RUN_FILE_MODE: u32 = 0o600;

/// The environment variable the agents' programs are looked up through.
const PATH_VARIABLE: &str = "PATH";

/// The identity git is run with to find a file: no commit is made, but a handle has one.
const LOOKUP_NAME: &str = "team-agents";

/// The e-mail of that identity.
const LOOKUP_EMAIL: &str = "team-agents@team-agents.invalid";

/// A run that is ready to start.
pub(super) struct Launch {
    /// The process to start.
    pub(super) process: ProcessSpec,
    /// Locations for a daemon-owned CLI settings snapshot, absent in off mode.
    pub(super) settings_plan: Option<super::cli_settings::SettingsPlan>,
    /// What reads its output.
    pub(super) parser: Box<dyn OutputParser>,
    /// Whether the prompt was written to a file instead of passed on the command line.
    pub(super) prompt_in_file: bool,
}

/// `path` as text, which the adapters need.
fn utf8(path: &Path) -> Result<&str, RunError> {
    path.to_str().ok_or_else(|| RunError::PathNotUtf8 {
        path: path.to_path_buf(),
    })
}

/// `path` as an absolute path.
fn absolute(path: &Path) -> Result<AbsolutePath, RunError> {
    AbsolutePath::from_str(utf8(path)?).map_err(|source| RunError::Path {
        path: path.to_path_buf(),
        source,
    })
}

/// A variable name that is a literal of this module.
fn env_name(name: &'static str) -> Result<EnvName, RunError> {
    EnvName::from_str(name).map_err(|source| RunError::EnvName { name, source })
}

/// The names of the environment variables that carry the `n`th item of the configuration given to git: its key and its
/// value. Git reads as many as `GIT_CONFIG_COUNT` says.
const CONFIG_VARIABLES: [(&str, &str); 8] = [
    ("GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0"),
    ("GIT_CONFIG_KEY_1", "GIT_CONFIG_VALUE_1"),
    ("GIT_CONFIG_KEY_2", "GIT_CONFIG_VALUE_2"),
    ("GIT_CONFIG_KEY_3", "GIT_CONFIG_VALUE_3"),
    ("GIT_CONFIG_KEY_4", "GIT_CONFIG_VALUE_4"),
    ("GIT_CONFIG_KEY_5", "GIT_CONFIG_VALUE_5"),
    ("GIT_CONFIG_KEY_6", "GIT_CONFIG_VALUE_6"),
    ("GIT_CONFIG_KEY_7", "GIT_CONFIG_VALUE_7"),
];

/// The configuration of the `git` of a run, given in its environment so that it wins over the files of the human and of
/// the repository: how commits are signed, and where the hooks are (`hooks`, when the run has them).
fn git_config(identity: &CommitIdentity, hooks: Option<&Path>) -> Result<Vec<(&'static str, String)>, RunError> {
    let mut config = Vec::new();
    match identity.signing_key() {
        Some(key) => config.extend([
            ("commit.gpgsign", "true".to_owned()),
            ("gpg.format", "ssh".to_owned()),
            ("user.signingkey", utf8(key.as_path())?.to_owned()),
        ]),
        // The human's own configuration may sign every commit with a key the agent does not have.
        None => config.push(("commit.gpgsign", "false".to_owned())),
    }
    if let Some(hooks) = hooks {
        config.push(("core.hooksPath", utf8(hooks)?.to_owned()));
    }
    Ok(config)
}

/// What makes the `git` an agent runs commit as `identity`: the author and the committer, and whether and with which
/// key a commit is signed. Without it the commits of a run are the human's, whose configuration git reads. `hooks` is
/// the hooks directory of the run, if it has one.
fn identity_env(identity: &CommitIdentity, hooks: Option<&Path>) -> Result<Vec<(&'static str, String)>, RunError> {
    let mut env = vec![
        ("GIT_AUTHOR_NAME", identity.name().to_owned()),
        ("GIT_AUTHOR_EMAIL", identity.email().to_owned()),
        ("GIT_COMMITTER_NAME", identity.name().to_owned()),
        ("GIT_COMMITTER_EMAIL", identity.email().to_owned()),
    ];
    let config = git_config(identity, hooks)?;
    env.push(("GIT_CONFIG_COUNT", config.len().to_string()));
    for ((key, value), (key_variable, value_variable)) in config.into_iter().zip(CONFIG_VARIABLES) {
        env.push((key_variable, key.to_owned()));
        env.push((value_variable, value));
    }
    Ok(env)
}

/// Appends one `key=value` entry to the `GIT_CONFIG_*` slots of `env` and updates `GIT_CONFIG_COUNT`.
///
/// # Errors
/// [`RunError::GitConfigSlots`] when `GIT_CONFIG_COUNT` is not a valid slot index or all slots in
/// `CONFIG_VARIABLES` are already used; [`RunError::EnvName`] if a variable name cannot be constructed.
fn add_git_config(env: &mut BTreeMap<EnvName, String>, key: &'static str, value: &str) -> Result<(), RunError> {
    let count_var = env_name("GIT_CONFIG_COUNT")?;
    let count = match env.get(&count_var) {
        None => 0usize,
        Some(raw) => {
            let Ok(parsed) = raw.parse::<usize>() else {
                return Err(RunError::GitConfigSlots { count: raw.clone() });
            };
            parsed
        }
    };
    let Some(&(key_var, value_var)) = CONFIG_VARIABLES.get(count) else {
        return Err(RunError::GitConfigSlots {
            count: count.to_string(),
        });
    };
    let next_count = count.checked_add(1).ok_or_else(|| RunError::GitConfigSlots {
        count: count.to_string(),
    })?;
    let key_name = env_name(key_var)?;
    let value_name = env_name(value_var)?;
    env.insert(key_name, key.to_owned());
    env.insert(value_name, value.to_owned());
    env.insert(count_var, next_count.to_string());
    Ok(())
}

/// The variables a run of `task` gets from how its team publishes its items: `AGENT_PUBLICATION` for a team that
/// publishes every item from its own branch, and nothing for an integration team or a task outside any team — without
/// the variable the commit guard judges a merge the way it does today.
///
/// # Errors
/// [`RunError::State`] when the state of the home cannot be read: how the run's team publishes is then unknown, and
/// the run is not told a mode the state did not say.
async fn publication_env(store: &StateStore, task: &TaskId) -> Result<Vec<(&'static str, &'static str)>, RunError> {
    let state = store.load().await.map_err(|source| RunError::State { source })?;
    let Some(found) = state.find_task(task) else {
        return Ok(Vec::new());
    };
    let told = match found.team.publication() {
        PublicationMode::PerItem => Some((PublicationMode::ENVIRONMENT_VARIABLE, PublicationMode::PER_ITEM_VALUE)),
        PublicationMode::Integration => None,
    };
    Ok(told.into_iter().collect())
}

/// Makes the hooks directory of a run in its `run_dir`, which `core.hooksPath` is to name. A checkout that cannot be
/// given hooks (it is no repository, or git fails) is run without them and the reason is logged: the checks before the
/// review look at the commits again. The error is returned too, for the note that tells the run has no guard.
async fn guard_hooks(parts: &EngineParts, job: &RunJob, git: &Git, run_dir: &Path) -> Result<PathBuf, HooksError> {
    let agent = parts.agent_binary_dir.as_path().join(AGENT_PROGRAM);
    let installed = install_hooks(git, &run_dir.join(HOOKS_DIR), &agent).await;
    if let Err(error) = &installed {
        tracing::warn!(
            event = LogEvent::GitCallFailed.as_str(),
            task = %job.task,
            error = %error_chain(error),
            "the git of the run gets no hook that refuses a commit of a frozen test"
        );
    }
    installed
}

/// Lays down the copy of the session prompt that the run reads, from the protected record the daemon keeps: the run's
/// writable directory gets the copy, which is never read back.
async fn lay_down_session_prompt_copy(parts: &EngineParts, job: &RunJob) -> Result<(), RunError> {
    let home = parts.store.home();
    let protected = home.session_prompt_file(&job.task);
    let text = match tokio::fs::read_to_string(&protected).await {
        Ok(text) => text,
        // A task started before the prompt was kept has no record: there is no prompt to copy, as there was none to read.
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(RunError::LayDown {
                path: protected,
                source,
            });
        }
    };
    write_file(&home.session_prompt_copy_file(&job.task), &text).await
}

/// Writes `content` to `path` (creating parent directories as needed) through a temporary file in the same directory
/// with mode `0o600` and renames it into place, so a reader — the CLI or a test — that opens the file early sees the
/// old file or the whole new one, never an empty or half-written one.
pub(super) async fn write_file(path: &Path, content: &str) -> Result<(), RunError> {
    let lay_down = |source| RunError::LayDown {
        path: path.to_path_buf(),
        source,
    };
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(lay_down)?;
    }
    let target = path.to_path_buf();
    let content = content.to_owned();
    tokio::task::spawn_blocking(move || write_file_atomic(&target, &content))
        .await
        .map_err(|source| lay_down(io::Error::other(source)))?
        .map_err(lay_down)
}

/// Writes `content` to a temporary file beside `target`, sets its mode to [`RUN_FILE_MODE`], and renames it over
/// `target`. Any error drops the temporary file before returning, leaving none behind.
fn write_file_atomic(target: &Path, content: &str) -> io::Result<()> {
    let dir = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        Some(_) => Path::new("."),
        None => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path has no parent directory",
            ));
        }
    };
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(content.as_bytes())?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(RUN_FILE_MODE))?;
    file.persist(target).map_err(|failed| failed.error)?;
    Ok(())
}

/// Why the guard of a run is off and what the reason adds: the path of a binary that is missing, or the error that kept
/// the hooks from being made. The detail is empty when there is none.
struct GuardOffNote {
    /// The reason.
    reason: GuardOff,
    /// A path or an error chain; empty when the reason has nothing to add.
    detail: String,
}

/// Logs `commit_guard_off` once and writes the reason to `<run_dir>/commit-guard-off` when the guard of
/// this run is not working. A run outside a task worktree logs nothing. `hooks` is what `guard_hooks` made.
async fn record_guard_off(parts: &EngineParts, job: &RunJob, hooks: &Result<PathBuf, HooksError>) {
    let home = parts.store.home();
    let Some((repo_name, _task)) = home.worktree_of(job.working_dir.as_path()) else {
        return;
    };
    let Some(GuardOffNote { reason, detail }) = guard_off(parts, &repo_name, hooks.as_ref().err()).await else {
        return;
    };
    tracing::warn!(
        event = LogEvent::CommitGuardOff.as_str(),
        task = %job.task,
        run = %job.run,
        reason = reason.as_str(),
        detail = detail,
        "the commit guard of this run is not working"
    );
    let note = if detail.is_empty() {
        format!("{}\n", reason.as_str())
    } else {
        format!("{}\n{}\n", reason.as_str(), detail)
    };
    // The run directory may not exist yet: a CLI that writes no file of its own has none until its process starts.
    if let Err(error) = write_file(&home.commit_guard_off_file(&job.task, &job.run), &note).await {
        // The note is a help for `agent status`; the run goes on without it. `git_call_failed` is the warning the
        // run's preparation has for a file the guard could not leave (docs/log.md).
        tracing::warn!(
            event = LogEvent::GitCallFailed.as_str(),
            task = %job.task,
            run = %job.run,
            error = %error_chain(&error),
            "cannot write the commit-guard-off note"
        );
    }
}

/// Whether the commit guard of this run is not working, and why. Returns `None` when the guard is
/// working: the configuration says it is on, the binary is an executable file and the hooks were installed.
/// `hooks_error` is why the hooks could not be made, if they could not.
async fn guard_off(
    parts: &EngineParts,
    repo_name: &RepoName,
    hooks_error: Option<&HooksError>,
) -> Option<GuardOffNote> {
    if let Some(repo) = parts.config.repo(repo_name)
        && repo.commit_guard == CommitGuard::Disabled
    {
        return Some(GuardOffNote {
            reason: GuardOff::Disabled,
            detail: String::new(),
        });
    }
    let agent = parts.agent_binary_dir.as_path().join(AGENT_PROGRAM);
    if !is_executable_file(&agent).await {
        return Some(GuardOffNote {
            reason: GuardOff::NoBinary,
            detail: agent.display().to_string(),
        });
    }
    hooks_error.map(|error| GuardOffNote {
        reason: GuardOff::NoHooks,
        detail: error_chain(error),
    })
}

/// Whether `path` is a file somebody may execute, as the hooks test it (`[ -x ]`). A path that cannot be looked at
/// is none: the hook skips the guard for it too.
async fn is_executable_file(path: &Path) -> bool {
    match tokio::fs::metadata(path).await {
        Ok(metadata) => metadata.is_file() && metadata.permissions().mode() & EXECUTE_BITS != 0,
        Err(error) => {
            // A binary that is not there, or that cannot be looked at, gives the run no guard: the answer is "no".
            tracing::debug!(%error, path = %path.display(), "the agent binary of the guard cannot be looked at");
            false
        }
    }
}

/// Makes `job` ready: the prompt, the adapter's run, its files, what it keeps out of git, its process, and
/// any configured Landlock sandbox wrapper.
#[cfg(test)]
pub(super) async fn prepare(
    parts: &EngineParts,
    job: &RunJob,
    account: Option<&AccountName>,
    sandbox_ctx: Option<&SandboxRunContext>,
    kernel_support: Option<crate::sandbox::KernelSupport>,
) -> Result<Launch, RunError> {
    prepare_with_git(
        parts,
        job,
        &lookup_git(&job.working_dir),
        account,
        sandbox_ctx,
        kernel_support,
    )
    .await
}

/// Makes `job` ready using `git` for worktree exclusions, guard hooks and sandbox metadata lookups.
#[cfg(test)]
pub(super) async fn prepare_with_git(
    parts: &EngineParts,
    job: &RunJob,
    git: &Git,
    account: Option<&AccountName>,
    sandbox_ctx: Option<&SandboxRunContext>,
    kernel_support: Option<crate::sandbox::KernelSupport>,
) -> Result<Launch, RunError> {
    prepare_with_git_and_cgroup(parts, job, git, account, sandbox_ctx, kernel_support, None).await
}

/// Makes `job` ready using `git` and an optional per-run cgroup directory.
pub(super) async fn prepare_with_git_and_cgroup(
    parts: &EngineParts,
    job: &RunJob,
    git: &Git,
    account: Option<&AccountName>,
    sandbox_ctx: Option<&SandboxRunContext>,
    kernel_support: Option<crate::sandbox::KernelSupport>,
    cgroup_dir: Option<&Path>,
) -> Result<Launch, RunError> {
    let mut launch = prepare_unsandboxed_with_git(parts, job, git, account).await?;
    launch.settings_plan = sandbox::apply_sandbox_and_cgroup_with_git(
        parts,
        job,
        git,
        sandbox_ctx,
        kernel_support,
        cgroup_dir,
        &mut launch.process,
    )
    .await?;
    Ok(launch)
}

/// Sets `AGENTS_PROMPTS_DIR` on `launch` so in-run hooks read the same prompt files as the daemon.
///
/// # Errors
/// [`RunError::PathNotUtf8`] when `prompts_dir` is not valid UTF-8.
pub(super) fn set_prompts_dir(launch: &mut Launch, prompts_dir: &Path) -> Result<(), RunError> {
    launch
        .process
        .env
        .insert(env_name(PROMPTS_DIR_VARIABLE)?, utf8(prompts_dir)?.to_owned());
    Ok(())
}

/// Supplies only the run process with credentials, after adapter and sandbox environment construction.
pub(super) fn set_run_credentials(
    launch: &mut Launch,
    job: &RunJob,
    home: &Path,
    token: &agent_core::protocol::ControlToken,
) -> Result<(), RunError> {
    launch
        .process
        .env
        .insert(env_name("AGENT_RUN_TASK")?, job.task.to_string());
    launch
        .process
        .env
        .insert(env_name("AGENT_RUN_TOKEN")?, token.expose().to_owned());
    launch
        .process
        .env
        .insert(env_name("AGENT_RUN_HOME")?, utf8(home)?.to_owned());
    Ok(())
}

/// Builds the unsandboxed [`Launch`] for `job` before sandbox rules and wrapping are applied.
#[cfg(test)]
async fn prepare_unsandboxed(
    parts: &EngineParts,
    job: &RunJob,
    account: Option<&AccountName>,
) -> Result<Launch, RunError> {
    prepare_unsandboxed_with_git(parts, job, &lookup_git(&job.working_dir), account).await
}

/// Builds the unsandboxed [`Launch`] for `job` using `git` for worktree exclusions and guard hooks.
async fn prepare_unsandboxed_with_git(
    parts: &EngineParts,
    job: &RunJob,
    git: &Git,
    account: Option<&AccountName>,
) -> Result<Launch, RunError> {
    if matches!(job.mode, RunMode::New { .. }) {
        write_file(&parts.store.home().session_prompt_file(&job.task), &job.prompt).await?;
    }
    lay_down_session_prompt_copy(parts, job).await?;
    let run_dir = parts.store.home().run_dir(&job.task, &job.run);
    let (prompt, prompt_in_file) = argument_prompt(parts, job, &run_dir).await?;
    let request = RunRequest {
        program: parts.config.binaries().program(job.cli).clone(),
        model: job.model.clone(),
        extra_args: job.extra_args.clone(),
        mode: job.mode.clone(),
        prompt,
        working_dir: job.working_dir.clone(),
        run_dir: absolute(&run_dir)?,
        mcp_servers: job.mcp_servers.clone(),
        context: job.context,
        output: job.output,
    };
    let adapter = adapter_for(job.cli);
    let max_turns = parts
        .store
        .home()
        .worktree_of(job.working_dir.as_path())
        .and_then(|(repo, _task)| parts.config.repository_config(&repo))
        .unwrap_or(&parts.config)
        .limits()
        .max_turns;
    let spec = adapter
        .build_run_with_max_turns(&request, max_turns)
        .map_err(|source| RunError::Build {
            task: job.task.clone(),
            source,
        })?;
    for file in &spec.files {
        write_file(file.path.as_path(), &file.content).await?;
    }
    keep_out_of_git_with_git(git, &spec.worktree_excludes)
        .await
        .map_err(|source| RunError::Exclude {
            worktree: spec.working_dir.as_path().to_path_buf(),
            source,
        })?;
    let hooks = guard_hooks(parts, job, git, &run_dir).await;
    record_guard_off(parts, job, &hooks).await;
    // A run without hooks is told by `record_guard_off` above; its error is logged and kept in the note.
    let hooks_path = match &hooks {
        Ok(path) => Some(path.as_path()),
        Err(_not_made) => None,
    };
    let account = account.map(|name| account_variables(parts, name)).transpose()?;
    let task_dir = parts.store.home().task_dir(&job.task);
    let access = parts.config.github().agent_access;
    github_access::prepare_directory(access, &task_dir).await?;
    let environment = base_agent_environment(
        &parts.secrets,
        account.as_ref(),
        &parts.agent_binary_dir,
        &parts.config.binaries().agent_path,
        EnvironmentLocation {
            home: parts.store.home().root(),
            task_dir: &task_dir,
            access,
        },
        &job.identity,
        hooks_path,
    )?;
    let mut env = environment.env;
    // How the team publishes is told only to a team that publishes every item from its own branch, and wins over a
    // secret of the same name: a run of such a team must never look like an integration run to its hook.
    for (name, value) in publication_env(parts.store.as_ref(), &job.task).await? {
        env.insert(env_name(name)?, value.to_owned());
    }
    // What the adapter sets is what its CLI needs to work: it wins over a secret of the same name.
    env.extend(spec.env);
    // The configured cache policy wins over inherited and secret environment values.
    let incremental = if parts.config.build().incremental { "1" } else { "0" };
    env.insert(env_name("CARGO_INCREMENTAL")?, incremental.to_owned());
    let process = ProcessSpec {
        program: spec.program,
        args: spec.args,
        env,
        remove: environment.remove,
        working_dir: spec.working_dir,
        stdout_file: run_dir.join(STDOUT_FILE),
        stderr_file: run_dir.join(STDERR_FILE),
    };
    Ok(Launch {
        process,
        settings_plan: None,
        parser: adapter.parser(),
        prompt_in_file,
    })
}

/// The prompt as the CLI gets it: itself (`false`), or a reference to its run file (`true`) for long prompts and
/// reader runs, whose final program section is added after sandbox assembly.
async fn argument_prompt(parts: &EngineParts, job: &RunJob, run_dir: &Path) -> Result<(String, bool), RunError> {
    if job.sandbox_profile != super::SandboxProfile::Reader && job.prompt.len() <= MAX_PROMPT_ARGUMENT_BYTES {
        return Ok((job.prompt.clone(), false));
    }
    let file: PathBuf = run_dir.join(PROMPT_FILE);
    write_file(&file, &job.prompt).await?;
    let values = Variables::new()
        .with("path", utf8(&file)?)
        .map_err(|source| RunError::PromptFileVariable { source })?;
    let prompt = parts
        .texts
        .render(HarnessPrompt::PromptFile, &values)
        .map_err(|source| RunError::PromptFile { source })?;
    Ok((prompt, true))
}

/// Completes the reader prompt after canonical executable grants have been assembled.
async fn reader_prompt(parts: &EngineParts, job: &RunJob, programs: &[AbsolutePath]) -> Result<(), RunError> {
    let programs = programs
        .iter()
        .map(|path| format!("- {}", path.as_path().display()))
        .collect::<Vec<_>>()
        .join("\n");
    let values = Variables::new()
        .with("programs", programs)
        .map_err(|source| RunError::StrictProgramsVariable { source })?;
    let section = parts
        .texts
        .render(HarnessPrompt::StrictPrograms, &values)
        .map_err(|source| RunError::StrictPrograms { source })?;
    let prompt = format!("{}\n\n{section}", job.prompt);
    let home = parts.store.home();
    write_file(&home.run_dir(&job.task, &job.run).join(PROMPT_FILE), &prompt).await?;
    if matches!(job.mode, RunMode::New { .. }) {
        write_file(&home.session_prompt_file(&job.task), &prompt).await?;
    }
    lay_down_session_prompt_copy(parts, job).await
}

/// The directories of the `PATH` the agents run with: the daemon executable directory first, then the configured
/// `agent_path` directories without duplicating the daemon directory.
#[must_use]
pub fn agent_path_directories<'a>(agent_binary_dir: &'a Path, agent_path: &'a [AbsolutePath]) -> Vec<&'a Path> {
    let mut directories = Vec::with_capacity(agent_path.len() + 1);
    directories.push(agent_binary_dir);
    for path in agent_path {
        if path.as_path() != agent_binary_dir {
            directories.push(path.as_path());
        }
    }
    directories
}

/// Commit identity used for read-only worktree lookups during run launch and history capture.
pub(super) fn lookup_identity() -> CommitIdentity {
    CommitIdentity::new(LOOKUP_NAME.to_owned(), LOOKUP_EMAIL.to_owned(), None)
}

/// Git in `worktree`, to read from: no commit is made, but a handle has an identity.
pub(super) fn lookup_git(worktree: &AbsolutePath) -> Git {
    Git::new(worktree.clone(), lookup_identity())
}

/// Adds the `patterns` to `info/exclude` through `git`, those it does not have yet.
///
/// # Errors
/// [`ExcludeCause::Git`] when git cannot say where the file is (the directory is no repository);
/// [`ExcludeCause::Io`] when the file cannot be read or written.
pub async fn keep_out_of_git_with_git(git: &Git, patterns: &[String]) -> Result<(), ExcludeCause> {
    if patterns.is_empty() {
        return Ok(());
    }
    let file = git.info_exclude_file().await?;
    let io_error = |source| ExcludeCause::Io {
        path: file.clone(),
        source,
    };
    let present = match tokio::fs::read_to_string(&file).await {
        Ok(text) => text,
        // A repository without the file has no exclusions yet: the file is made below.
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => return Err(io_error(source)),
    };
    let missing: Vec<&String> = patterns
        .iter()
        .filter(|pattern| !present.lines().any(|line| line == pattern.as_str()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    if let Some(dir) = file.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(io_error)?;
    }
    let mut added = String::new();
    if !present.is_empty() && !present.ends_with('\n') {
        added.push('\n');
    }
    for pattern in missing {
        added.push_str(pattern);
        added.push('\n');
    }
    // Appended, not rewritten: another run of the same repository may be adding its own lines.
    let mut handle = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .await
        .map_err(io_error)?;
    handle.write_all(added.as_bytes()).await.map_err(io_error)?;
    handle.flush().await.map_err(io_error)
}

/// Adds the `patterns` to the file that keeps paths out of git for the worktree (`info/exclude`, shared by every
/// worktree of its repository), those it does not have yet.
///
/// # Errors
/// [`ExcludeCause::Git`] when git cannot say where the file is (the directory is no repository);
/// [`ExcludeCause::Io`] when the file cannot be read or written.
pub async fn keep_out_of_git(worktree: &AbsolutePath, patterns: &[String]) -> Result<(), ExcludeCause> {
    let git = lookup_git(worktree);
    keep_out_of_git_with_git(&git, patterns).await
}

/// The variables of the account an agent runs with: its `env` of `agents.toml` and its secrets of `secrets.toml`.
struct AccountVariables<'a> {
    /// The variables that are not secret.
    env: &'a BTreeMap<EnvName, EnvValue>,
    /// The secret variables; they win over `env` of the same name.
    secrets: Option<&'a BTreeMap<EnvName, Secret>>,
}

/// The variables of the account `name` the engine's configuration and secrets give.
fn account_variables<'a>(parts: &'a EngineParts, name: &'a AccountName) -> Result<AccountVariables<'a>, RunError> {
    let account = parts
        .config
        .accounts()
        .get(name)
        .ok_or_else(|| RunError::UnknownAccount { account: name.clone() })?;
    Ok(AccountVariables {
        env: account.env(),
        secrets: parts.secrets.account_env().get(name),
    })
}

impl AccountVariables<'_> {
    /// Puts the account's variables into `env`: its `env` first, then its secrets over it.
    fn add_to(&self, env: &mut BTreeMap<EnvName, String>) {
        for (name, value) in self.env {
            env.insert(name.clone(), value.as_str().to_owned());
        }
        for (name, secret) in self.secrets.into_iter().flatten() {
            env.insert(name.clone(), secret.expose().to_owned());
        }
    }
}

/// Locations and credential access shared by run and command-check environments.
#[derive(Debug, Clone, Copy)]
pub struct EnvironmentLocation<'a> {
    /// The daemon home exposed to agent commands.
    pub home: &'a Path,
    /// Task-private files, including the empty gh login directory.
    pub task_dir: &'a Path,
    /// Credential policy applied after configured environment values.
    pub access: AgentAccess,
}

/// Configured environment values and inherited names removed before spawning an agent command.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentEnvironment {
    /// Values passed to the child after removals have been applied.
    pub env: BTreeMap<EnvName, String>,
    /// Inherited names stripped before applying the configured values.
    pub remove: Vec<EnvName>,
}

impl std::fmt::Debug for AgentEnvironment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentEnvironment")
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("remove", &self.remove)
            .finish()
    }
}

/// The base environment of a run or command check of an agent with `identity`: the agents' secrets, `PATH`,
/// `AGENTS_HOME`, and the commit identity (with optional `hooks`).
fn base_agent_environment(
    secrets: &agent_core::config::Secrets,
    account: Option<&AccountVariables<'_>>,
    agent_binary_dir: &AbsolutePath,
    agent_path: &[AbsolutePath],
    location: EnvironmentLocation<'_>,
    identity: &CommitIdentity,
    hooks: Option<&Path>,
) -> Result<AgentEnvironment, RunError> {
    let mut env = BTreeMap::new();
    for (name, secret) in secrets.agent_env() {
        env.insert(name.clone(), secret.expose().to_owned());
    }
    if let Some(account) = account {
        account.add_to(&mut env);
    }
    let directories = agent_path_directories(agent_binary_dir.as_path(), agent_path);
    let joined = std::env::join_paths(directories).map_err(|source| RunError::AgentPath { source })?;
    let path = joined
        .into_string()
        .map_err(|path| RunError::PathNotUtf8 { path: path.into() })?;
    env.insert(env_name(PATH_VARIABLE)?, path);
    // The `agent` commands the run starts (`agent gate`) find the daemon of this home.
    env.insert(env_name(HOME_VARIABLE)?, utf8(location.home)?.to_owned());
    // The commits of the run are the agent's: this wins over a secret of the same name.
    for (name, value) in identity_env(identity, hooks)? {
        env.insert(env_name(name)?, value);
    }
    let remove = github_access::environment(location.access, secrets, location.task_dir)?.apply(&mut env)?;
    Ok(AgentEnvironment { env, remove })
}

/// The environment of a command check of a task whose agent has `identity`: the variables a run of that agent gets from
/// the daemon (the agents' secrets, `PATH` and `HOME`, the commit identity), and no other secret of the daemon.
///
/// # Errors
/// [`RunError`] when the `PATH` cannot be joined or is not UTF-8, or `home` is not UTF-8.
pub fn check_environment(
    secrets: &agent_core::config::Secrets,
    agent_binary_dir: &AbsolutePath,
    agent_path: &[AbsolutePath],
    home: &Path,
    identity: &CommitIdentity,
) -> Result<Vec<(String, String)>, RunError> {
    let env = base_agent_environment(
        secrets,
        None,
        agent_binary_dir,
        agent_path,
        EnvironmentLocation {
            home,
            task_dir: home,
            access: AgentAccess::Inherit,
        },
        identity,
        None,
    )?;
    Ok(env.env.into_iter().map(|(k, v)| (k.as_str().to_owned(), v)).collect())
}

/// Builds a command check's environment with the task's configured GitHub access.
///
/// # Errors
/// [`RunError`] if credentials are missing, paths are invalid, or the private gh directory cannot be created.
pub async fn check_environment_with_access(
    secrets: &agent_core::config::Secrets,
    agent_binary_dir: &AbsolutePath,
    agent_path: &[AbsolutePath],
    location: EnvironmentLocation<'_>,
    identity: &CommitIdentity,
) -> Result<AgentEnvironment, RunError> {
    github_access::prepare_directory(location.access, location.task_dir).await?;
    base_agent_environment(secrets, None, agent_binary_dir, agent_path, location, identity, None)
}

#[cfg(test)]
mod tests;
