//! Prepares the Landlock sandbox for a run: builds `sandbox-rules.json`, checks kernel support, writes
//! `sandbox-status`, logs the outcome, and wraps the `ProcessSpec` in `agent sandbox-exec`.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{AbsolutePath, EnvName, Program, SandboxMode};
use agent_core::ids::{AgentName, BranchName, TaskId};
use agent_core::kinds::CliKind;
use agent_core::log::LogEvent;
use agent_core::sandbox::{
    AGENT_BRANCH_LOG_DIR, AGENT_BRANCH_REF_DIR, AgentSandboxConfig, RunEnvironment, TASK_BUILD_CACHES,
    TASK_PRIVATE_DIRS, TaskPlaces, TeammatePlaces, cli_fixed_state, cli_granted_paths, cli_socket_dir_in,
    cli_socket_root, missing_cli_state, overlaps_any, protected_cli_directories, sandbox_rules,
};
use agent_core::state::Team;
use tokio::io::AsyncWriteExt as _;

use super::packed_refs::{PackedRefsOutcome, prepare_packed_refs};
use super::{
    AGENT_PROGRAM, EngineParts, RunError, RunJob, SandboxRunContext, absolute, add_git_config, agent_path_directories,
    env_name, utf8, write_file,
};
use crate::agentbus::AgentBus;
use crate::cli_socket::ensure_private_leaf;
use crate::process::{ProcessSpec, error_chain};
use crate::sandbox::{
    KernelSupport, STRIPPED_DBUS_ENV, SandboxPlan, SandboxRules as RuntimeRules, decide, probe_kernel,
};
use crate::store::Home;

/// Subcommand name passed to `agent` to enforce the Landlock sandbox before `exec`.
const SANDBOX_EXEC_SUBCOMMAND: &str = "sandbox-exec";
/// Keeps ref directories nonempty: git removes empty parents, invalidating inode-bound Landlock grants (#939).
/// This must be a directory because `git fsck` rejects non-ref files under `refs/`.
const KEEP_DIR: &str = ".keep";
/// The variable that names git's global configuration file in place of `~/.gitconfig`.
const GIT_CONFIG_GLOBAL_ENV: &str = "GIT_CONFIG_GLOBAL";
/// The variable that names the directory for temporary files.
const TMPDIR_ENV: &str = "TMPDIR";
/// The variable that names the test lock of `tools/test-lock.sh` and of the gate's code (#901).
const TEST_LOCK_FILE_ENV: &str = "TEST_LOCK_FILE";
/// The name of a sandboxed run's own test lock inside its task's `tmp`, the machine lock's name.
const TEST_LOCK_FILE_NAME: &str = ".make.command.lck";
/// Longest path of a daemon socket, in bytes: a Unix `sun_path` holds 108 bytes including its terminating NUL.
const MAX_DAEMON_SOCKET_PATH_BYTES: usize = 107;
/// Bytes reserved after a run's temporary directory for a daemon home and its `sockets/bus-<task>.sock` path.
const DAEMON_SOCKET_PATH_RESERVE_BYTES: usize = 64;
/// Longest run temporary directory path in bytes that leaves room for a daemon socket path.
const MAX_RUN_TMPDIR_BYTES: usize = MAX_DAEMON_SOCKET_PATH_BYTES - DAEMON_SOCKET_PATH_RESERVE_BYTES;

/// Resolved agent identity and team places used to compute `sandbox-rules.json`.
struct ResolvedContext {
    /// Agent name, when known from the daemon context, `state.json`, or the commit identity.
    agent: Option<AgentName>,
    /// Display name for logs and errors when the agent is not a configured [`AgentName`].
    agent_label: String,
    /// Other tasks' worktrees granted read-only in `full` mode, and the task directories whose listed entries are granted.
    teammate_places: Vec<TeammatePlaces>,
    /// Repository main checkout outside its git directory (never granted readable or writable).
    repo_checkout: Option<AbsolutePath>,
    /// The base branch of the task's repository, whose `origin/<base>` is fetched before a sandboxed start.
    base_branch: Option<BranchName>,
}

/// Applies the configured Landlock sandbox to `process` if the agent's effective mode is not [`SandboxMode::Off`].
///
/// Leaves any previous `sandbox-status` and `sandbox-rules.json` intact until a sandboxed run atomically replaces
/// them, so `agent status` never loses a task's `sandbox:` line while its next run is prepared. When the effective
/// mode is `Off`, `process` is left untouched and any stale sandbox files are removed; when preparation fails or is
/// refused, stale sandbox files are cleared on a best-effort basis and the original error is returned.
///
/// # Errors
/// [`RunError`] if stale sandbox files cannot be removed on an unsandboxed run, `state.json` cannot be read, `HOME`
/// is missing, CLI state paths cannot be prepared, rules cannot be serialized or validated, the host lacks the
/// required Landlock support ([`RunError::SandboxUnavailable`]), or files cannot be written.
#[cfg(test)]
pub(super) async fn apply_sandbox(
    parts: &EngineParts,
    job: &RunJob,
    sandbox: Option<&SandboxRunContext>,
    kernel_support: Option<KernelSupport>,
    process: &mut ProcessSpec,
) -> Result<(), RunError> {
    apply_sandbox_with_git(
        parts,
        job,
        &super::lookup_git(&job.working_dir),
        sandbox,
        kernel_support,
        process,
    )
    .await
    .map(|_| ())
}

/// Applies the Landlock sandbox wrapper using `git` for worktree metadata lookups.
///
/// Any previous `sandbox-status` and `sandbox-rules.json` stay in place until a sandboxed run replaces them
/// atomically, and are cleared only when the run is unsandboxed or preparation fails (#889).
#[cfg(test)]
pub(super) async fn apply_sandbox_with_git(
    parts: &EngineParts,
    job: &RunJob,
    git: &crate::git::Git,
    sandbox: Option<&SandboxRunContext>,
    kernel_support: Option<KernelSupport>,
    process: &mut ProcessSpec,
) -> Result<Option<super::super::cli_settings::SettingsPlan>, RunError> {
    apply_sandbox_and_cgroup_with_git(parts, job, git, sandbox, kernel_support, None, process).await
}

/// Applies the Landlock sandbox wrapper and optional per-run `--cgroup` wrapper using `git` for worktree metadata.
pub(super) async fn apply_sandbox_and_cgroup_with_git(
    parts: &EngineParts,
    job: &RunJob,
    git: &crate::git::Git,
    sandbox: Option<&SandboxRunContext>,
    kernel_support: Option<KernelSupport>,
    cgroup_dir: Option<&Path>,
    process: &mut ProcessSpec,
) -> Result<Option<super::super::cli_settings::SettingsPlan>, RunError> {
    match prepare_sandbox(parts, job, git, sandbox, kernel_support, cgroup_dir, process).await {
        Ok(Some(plan)) => Ok(Some(plan)),
        Ok(None) => {
            clear_sandbox_files(parts.store.home(), &job.task).await?;
            if let Some(dir) = cgroup_dir {
                wrap_process_spec(parts, None, Some(dir), process)?;
            }
            Ok(None)
        }
        Err(error) => {
            if let Err(cleanup_error) = clear_sandbox_files(parts.store.home(), &job.task).await {
                // Cleanup is best-effort while another error is already being returned; preserve the original refusal.
                tracing::warn!(
                    error = %cleanup_error,
                    task = %job.task,
                    "failed to clear stale sandbox files after a refused run"
                );
            }
            Err(error)
        }
    }
}

/// Computes the sandbox rules, writes `sandbox-rules.json` and `sandbox-status`, and wraps `process`.
async fn prepare_sandbox(
    parts: &EngineParts,
    job: &RunJob,
    git: &crate::git::Git,
    sandbox: Option<&SandboxRunContext>,
    kernel_support: Option<KernelSupport>,
    cgroup_dir: Option<&Path>,
    process: &mut ProcessSpec,
) -> Result<Option<super::super::cli_settings::SettingsPlan>, RunError> {
    if initial_sandbox_mode(parts, job, sandbox) == Some(SandboxMode::Off) {
        return Ok(None);
    }

    let context = resolve_context(parts, job, sandbox).await?;
    let mode = context.agent.as_ref().map_or_else(
        || parts.config.sandbox().mode(),
        |name| parts.config.sandbox_mode_of(name),
    );
    if mode == SandboxMode::Off {
        return Ok(None);
    }

    let private = private_dirs(parts, job)?;
    let run_env = build_run_environment(parts, job, process, private.temp.clone()).await?;
    refuse_without_cli_variable(parts, job, &context, &run_env).await?;
    // The account's own variables win over the global ones: a grant follows the value the account names, and the
    // refusal above already required that value to be set in the account.
    let mut grant_env = process.env.clone();
    grant_env.extend(account_variables(parts, &context));
    let git_common_dir = common_dir_of(job, git).await?;
    let owner_places = owner_places_for_run(job, git, &context, git_common_dir.as_ref()).await?;
    let task_places = build_task_places(parts, job, git, &context, git_common_dir).await?;
    let agent_config = AgentSandboxConfig {
        cli: job.cli,
        mode,
        extra_writable: parts.config.sandbox().extra_writable().to_vec(),
        extra_readable: parts.config.sandbox().extra_readable().to_vec(),
        account_env: grant_env.clone(),
        signing_key: parts.config.git().signing_key.clone(),
    };
    let core_rules = match job.sandbox_profile {
        crate::run::SandboxProfile::Standard => {
            let Some(rules) = sandbox_rules(&task_places, &agent_config, &run_env) else {
                return Ok(None);
            };
            rules
        }
        crate::run::SandboxProfile::Reader => {
            let mut programs = parts.config.security().reader_programs().to_vec();
            programs.push(process.program.clone());
            programs.extend(
                job.mcp_servers
                    .get(&agent_core::cli::McpServerKind::Agentbus)
                    .map(|command| command.program().clone()),
            );
            reader::rules(&task_places, &agent_config, &run_env, &programs, &job.task).await?
        }
    };
    let core_rules = owner_places
        .into_iter()
        .fold(core_rules, agent_core::sandbox::SandboxRules::with_trusted_writable);
    prepare_build_caches(&mut process.env, &task_places.task_dir).await?;
    let support = kernel_support.unwrap_or_else(probe_kernel);
    // The kernel decides first: a host without the Landlock support the rules need is reported as such,
    // before the hosted bus inputs are checked against the grants.
    decide_or_refuse(
        job,
        &context.agent_label,
        &runtime_rules_of(job, &core_rules, run_env.home.as_path())?,
        support,
        mode,
    )?;
    let core_rules = hosted_rules(parts, job, &task_places, core_rules)?;
    let runtime_rules = runtime_rules_of(job, &core_rules, run_env.home.as_path())?;
    let rules_json = rules_document(job, &core_rules, run_env.home.as_path())?;
    let plan = decide_or_refuse(job, &context.agent_label, &runtime_rules, support, mode)?;
    if let Some(programs) = runtime_rules.executable()
        && job.sandbox_profile == crate::run::SandboxProfile::Reader
    {
        super::reader_prompt(parts, job, programs).await?;
    }
    prepare_private_dirs(&private, run_env.home.as_path()).await?;
    prepare_cli_state_paths(job.cli, core_rules.writable(), run_env.home.as_path(), &grant_env).await?;

    let rules_path = parts.store.home().sandbox_rules_file(&job.task);
    write_file(&rules_path, &rules_json).await?;
    if parts.config.has_resources() {
        write_file(&parts.store.home().resource_base_rules_file(&job.task), &rules_json).await?;
    }
    let status_line = plan.status_line();
    let status_path = parts.store.home().sandbox_status_file(&job.task);
    write_file(&status_path, &format!("{status_line}\n")).await?;
    tracing::info!(
        event = LogEvent::SandboxApplied.as_str(),
        task = %job.task,
        run = %job.run,
        agent = %context.agent_label,
        mode = plan.mode().as_str(),
        status = %status_line,
        "sandbox applied"
    );

    name_private_dirs(&mut process.env, job.cli, &private)?;
    if plan.mode() == crate::sandbox::SandboxMode::Full {
        isolate_global_git_config(&mut process.env)?;
    }
    wrap_process_spec(parts, Some(&rules_path), cgroup_dir, process)?;
    Ok(Some(super::super::cli_settings::SettingsPlan::new(
        job,
        parts.store.home(),
        run_env.home.as_path(),
        &process.env,
    )))
}

/// Prepares writable branch namespaces only for runs that may change git storage.
async fn owner_places_for_run(
    job: &RunJob,
    git: &crate::git::Git,
    context: &ResolvedContext,
    common: Option<&AbsolutePath>,
) -> Result<Vec<AbsolutePath>, RunError> {
    match job.sandbox_profile {
        crate::run::SandboxProfile::Standard => {
            let owner =
                prepare_sandbox_refs(job, git, context.agent.as_ref(), context.base_branch.as_ref(), common).await?;
            branch_owner_places(common, owner.as_ref())
        }
        crate::run::SandboxProfile::Reader => Ok(Vec::new()),
    }
}

/// Points git's global configuration at `/dev/null` unless `env` names one already (from `[agent_env]`).
///
/// In `full` the user's `~/.gitconfig` is not readable, and git exits 128 on an unreadable global configuration
/// (#766). The run gets its identity, signing and hooks through `GIT_CONFIG_*` slots, not from that file.
fn isolate_global_git_config(env: &mut BTreeMap<EnvName, String>) -> Result<(), RunError> {
    env.entry(env_name(GIT_CONFIG_GLOBAL_ENV)?)
        .or_insert_with(|| "/dev/null".to_owned());
    Ok(())
}

/// The directories a sandboxed run keeps its temporary files, Serena's data and its test lock in (item 7.1). A
/// standard run's temporary files live in its private directory under the daemon's temporary root; a strict reader
/// keeps them in the task's `tmp` because its rules grant no write outside the task folder. The test lock and Serena's
/// home stay in the task.
struct PrivateDirs {
    /// The run's `TMPDIR`, `TMP` and `TEMP`: `<socket root>/<task>` for a standard run, `<task dir>/tmp` for a strict
    /// reader.
    temp: AbsolutePath,
    /// `<socket root>/<task>` when the run has a private CLI socket directory; `None` for a strict reader, whose
    /// rules grant no write outside the task folder.
    socket_dir: Option<AbsolutePath>,
    /// `<task dir>/tmp`: holds the run's `TEST_LOCK_FILE` and a strict reader's temporary files.
    task_tmp: AbsolutePath,
    /// `<task dir>/cache/serena`: the run's `SERENA_HOME`.
    serena: AbsolutePath,
    /// The task's directory: the private socket directory must belong to the same user as it.
    task_dir: AbsolutePath,
}

/// Name of Serena's configuration file in its home, which a new Serena home starts with a copy of.
const SERENA_CONFIG_FILE: &str = "serena_config.yml";

/// Works out the [`PrivateDirs`] of the run of `job`.
fn private_dirs(parts: &EngineParts, job: &RunJob) -> Result<PrivateDirs, RunError> {
    private_dirs_in(parts, job, &cli_socket_root())
}

/// Works out the [`PrivateDirs`] of the run of `job` under `socket_root`.
fn private_dirs_in(parts: &EngineParts, job: &RunJob, socket_root: &Path) -> Result<PrivateDirs, RunError> {
    let task_dir = absolute(&parts.store.home().task_dir(&job.task))?;
    let task_tmp = absolute(&task_dir.as_path().join("tmp"))?;
    let (temp, socket_dir) = match job.sandbox_profile {
        crate::run::SandboxProfile::Standard => {
            let Some(temp_path) = cli_socket_dir_in(socket_root, &task_dir) else {
                return Err(RunError::LayDown {
                    path: task_dir.as_path().to_path_buf(),
                    source: io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the task directory has no name for its private directory",
                    ),
                });
            };
            let temp = absolute(&temp_path)?;
            check_temporary_dir_length(&temp)?;
            (temp.clone(), Some(temp))
        }
        crate::run::SandboxProfile::Reader => (task_tmp.clone(), None),
    };
    Ok(PrivateDirs {
        temp,
        socket_dir,
        task_tmp,
        serena: absolute(&task_dir.as_path().join("cache").join("serena"))?,
        task_dir,
    })
}

/// Refuses a run's temporary directory whose path leaves less than the reserved suffix within the socket path limit.
fn check_temporary_dir_length(temp: &AbsolutePath) -> Result<(), RunError> {
    use std::os::unix::ffi::OsStrExt as _;

    let length = temp.as_path().as_os_str().as_bytes().len();
    if length > MAX_RUN_TMPDIR_BYTES {
        return Err(RunError::SandboxTemporaryDirTooLong {
            path: temp.as_path().to_path_buf(),
            length,
            max: MAX_RUN_TMPDIR_BYTES,
        });
    }
    Ok(())
}

/// Creates the private directories of a run before its start: the task's `tmp` for its test lock and a strict
/// reader's temporary files, the run's private socket directory (mode `0700`) when it has one, and the Serena home
/// with a copy of the human's Serena configuration (when it exists and the copy is not there yet).
async fn prepare_private_dirs(dirs: &PrivateDirs, home: &Path) -> Result<(), RunError> {
    create_dir_all_at(dirs.task_tmp.as_path()).await?;
    if let Some(socket) = &dirs.socket_dir {
        create_socket_dir(socket, &dirs.task_dir).await?;
    }
    create_dir_all_at(dirs.serena.as_path()).await?;
    copy_serena_config(
        &home.join(".serena").join(SERENA_CONFIG_FILE),
        &dirs.serena.as_path().join(SERENA_CONFIG_FILE),
    )
    .await?;
    Ok(())
}

/// Creates `path` and its missing parents, mapping a failure to [`RunError::LayDown`].
async fn create_dir_all_at(path: &Path) -> Result<(), RunError> {
    tokio::fs::create_dir_all(path)
        .await
        .map_err(|source| RunError::LayDown {
            path: path.to_path_buf(),
            source,
        })
}

/// Copies Serena's configuration `from` into `to` when `from` exists and `to` does not; nothing already in `to` is
/// overwritten, so a Serena home that exists keeps its own settings.
async fn copy_serena_config(from: &Path, to: &Path) -> Result<(), RunError> {
    let text = match tokio::fs::read(from).await {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(RunError::LayDown {
                path: from.to_path_buf(),
                source,
            });
        }
    };
    // `create_new` is the atomic check: an existing configuration of the run is never replaced.
    let mut handle = match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .await
    {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(source) => {
            return Err(RunError::LayDown {
                path: to.to_path_buf(),
                source,
            });
        }
    };
    handle.write_all(&text).await.map_err(|source| RunError::LayDown {
        path: to.to_path_buf(),
        source,
    })?;
    handle.flush().await.map_err(|source| RunError::LayDown {
        path: to.to_path_buf(),
        source,
    })
}

/// Creates the run's private directory `socket` (mode `0700`) with its missing parents, or accepts one that is
/// already there when it belongs to the same user as the task's directory (see `ensure_private_leaf`).
async fn create_socket_dir(socket: &AbsolutePath, task_dir: &AbsolutePath) -> Result<(), RunError> {
    let Some(root) = socket.as_path().parent() else {
        return Err(RunError::LayDown {
            path: socket.as_path().to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidInput, "a socket directory has no root"),
        });
    };
    ensure_private_leaf(socket.as_path(), root, task_dir.as_path())
        .await
        .map_err(|source| RunError::LayDown {
            path: socket.as_path().to_path_buf(),
            source,
        })
}

/// Names the run's private directories in its environment (item 7.1): TMPDIR, TMP and TEMP name the run's temporary
/// directory, `SERENA_HOME` its Serena home, and the CLI's socket variable its private socket directory. `TEST_LOCK_FILE`
/// names a test lock in the task's `tmp` (#901): the run may not write the machine's `/tmp/.make.command.lck`, and the
/// tests it starts itself never queue on the machine lock anyway; `agent gate` runs outside the sandbox under the real
/// one. They win over the account's and the secrets' variables of the same names: a variable of the human's must not
/// move the run's files out of its task.
fn name_private_dirs(env: &mut BTreeMap<EnvName, String>, cli: CliKind, dirs: &PrivateDirs) -> Result<(), RunError> {
    let temp = dirs.temp.as_path().display().to_string();
    for key in [TMPDIR_ENV, "TMP", "TEMP"] {
        env.insert(env_name(key)?, temp.clone());
    }
    env.insert(
        env_name(TEST_LOCK_FILE_ENV)?,
        dirs.task_tmp.as_path().join(TEST_LOCK_FILE_NAME).display().to_string(),
    );
    env.insert(env_name("SERENA_HOME")?, dirs.serena.as_path().display().to_string());
    if let Some(socket) = &dirs.socket_dir {
        let variable = match cli {
            CliKind::Claude => Some("XDG_RUNTIME_DIR"),
            CliKind::Opencode => Some("OPENCODE_PTY_SOCKET_DIR"),
            CliKind::Codex | CliKind::Gemini => None,
        };
        if let Some(variable) = variable {
            env.insert(env_name(variable)?, socket.as_path().display().to_string());
        }
    }
    Ok(())
}

/// Creates task-owned caches before launch and gives them precedence over account and secret variables.
async fn prepare_build_caches(env: &mut BTreeMap<EnvName, String>, task_dir: &AbsolutePath) -> Result<(), RunError> {
    for (name, relative) in TASK_BUILD_CACHES {
        let path = task_dir.as_path().join("cache").join(relative);
        tokio::fs::create_dir_all(&path)
            .await
            .map_err(|source| RunError::LayDown {
                path: path.clone(),
                source,
            })?;
        env.insert(env_name(name)?, utf8(&path)?.to_owned());
    }
    Ok(())
}

/// The rules file of a sandboxed run: the core rules, with the run's own CLI state that they grant.
#[derive(serde::Serialize)]
struct RulesDocument<'a> {
    /// The rules the core built for the run.
    #[serde(flatten)]
    rules: &'a agent_core::sandbox::SandboxRules,
    /// The writable paths that are the fixed state of the run's CLI (agy's `~/.gemini`, #875), which the wrapper lets the
    /// run write although they are protected CLI directories. Left out when empty: the rules of every other CLI are
    /// written as before.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cli_state: Vec<AbsolutePath>,
}

/// Writes the rules document of `rules` for a run of `job.cli` whose `HOME` is `home`, as the wrapper reads it.
fn rules_document(job: &RunJob, rules: &agent_core::sandbox::SandboxRules, home: &Path) -> Result<String, RunError> {
    let fixed = cli_fixed_state(job.cli, home);
    let cli_state = rules
        .writable()
        .iter()
        .filter(|path| fixed.iter().any(|dir| dir.as_path() == path.as_path()))
        .cloned()
        .collect();
    serde_json::to_string_pretty(&RulesDocument { rules, cli_state }).map_err(|source| {
        RunError::SandboxRulesSerialize {
            task: job.task.clone(),
            source,
        }
    })
}

/// Parses the rules as the sandbox applies them, so a refusal names the rules that would be applied.
fn runtime_rules_of(
    job: &RunJob,
    rules: &agent_core::sandbox::SandboxRules,
    home: &Path,
) -> Result<RuntimeRules, RunError> {
    let json = rules_document(job, rules, home)?;
    RuntimeRules::parse(&json).map_err(|source| RunError::SandboxRulesInvalid {
        task: job.task.clone(),
        source,
    })
}

/// Decides the plan of `rules` on the host; a host that cannot apply it refuses the run with a logged notice.
fn decide_or_refuse(
    job: &RunJob,
    agent: &str,
    rules: &RuntimeRules,
    support: KernelSupport,
    mode: SandboxMode,
) -> Result<SandboxPlan, RunError> {
    decide(rules, support).map_err(|source| {
        tracing::error!(
            event = LogEvent::SandboxUnavailable.as_str(),
            task = %job.task,
            run = %job.run,
            agent = %agent,
            mode = mode.as_str(),
            error = %source,
            "sandbox unavailable: refusing to start run"
        );
        RunError::SandboxUnavailable {
            task: job.task.clone(),
            agent: agent.to_owned(),
            source,
        }
    })
}

/// Removes the shared bus directory from every sandboxed run and adds the relay socket when the run has one.
fn hosted_rules(
    parts: &EngineParts,
    job: &RunJob,
    task_places: &TaskPlaces,
    core_rules: agent_core::sandbox::SandboxRules,
) -> Result<agent_core::sandbox::SandboxRules, RunError> {
    let socket = match job.mcp_servers.get(&agent_core::cli::McpServerKind::Agentbus) {
        Some(command) => match command.args().as_slice() {
            [relay, socket] if relay == "_bus-relay" => Some(absolute(Path::new(socket))?),
            _ => None,
        },
        None => None,
    };
    // Every sandboxed run loses the shared bus directory, with or without a relay: a run without its bus must not be
    // able to rewrite the state of the bus of every team.
    let mut rules = core_rules.without_place(task_places.bus_dir.as_path());
    if let Some(socket) = socket {
        rules = rules.with_connectable(socket);
    }
    for places in [rules.writable(), rules.writable_no_remove()] {
        hosted::check_writable(places, parts.store.home().root()).map_err(|source| RunError::LayDown {
            path: parts.store.home().root().to_owned(),
            source,
        })?;
    }
    hosted::check_writable(rules.readable().unwrap_or_default(), parts.store.home().root()).map_err(|source| {
        RunError::LayDown {
            path: parts.store.home().root().to_owned(),
            source,
        }
    })?;
    let executable = std::env::current_exe().map_err(|source| RunError::LayDown {
        path: parts.store.home().root().to_owned(),
        source,
    })?;
    let mut protected = vec![
        executable.parent().unwrap_or(&executable),
        Path::new("/usr/bin"),
        Path::new("/bin"),
        Path::new("/usr/sbin"),
        Path::new("/sbin"),
    ];
    let bus = parts.config.binaries().agentbus.as_path();
    if bus.is_absolute() {
        protected.push(bus.parent().unwrap_or(bus));
    }
    for places in [rules.writable(), rules.writable_no_remove()] {
        hosted::check_programs(places, &protected).map_err(|source| RunError::LayDown {
            path: parts.store.home().root().to_owned(),
            source,
        })?;
    }
    Ok(rules)
}

/// Removes any stale `sandbox-status` and `sandbox-rules.json` left by an earlier run of `task`.
async fn clear_sandbox_files(home: &Home, task: &TaskId) -> Result<(), RunError> {
    for path in [
        home.sandbox_status_file(task),
        home.sandbox_rules_file(task),
        home.resource_base_rules_file(task),
    ] {
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(RunError::LayDown { path, source }),
        }
    }
    Ok(())
}

/// Determines the effective [`SandboxMode`] without loading `state.json` when it is unambiguously known.
///
/// Returns `None` when `sandbox` is `None` and `job.identity.name()` is a commit display name rather than an
/// [`AgentName`], unless global `[sandbox] mode` is `Off` and no configured agent or investigator has a non-`Off`
/// sandbox override. Returning `None` forces [`resolve_context`] to load `state.json` so per-agent overrides are never
/// silently bypassed.
fn initial_sandbox_mode(parts: &EngineParts, job: &RunJob, sandbox: Option<&SandboxRunContext>) -> Option<SandboxMode> {
    if let Some(ctx) = sandbox {
        return Some(parts.config.sandbox_mode_of(&ctx.agent));
    }
    match AgentName::from_str(job.identity.name()) {
        Ok(name) => Some(parts.config.sandbox_mode_of(&name)),
        Err(error) => {
            // Standalone runs without a state entry may use a non-AgentName commit display name.
            tracing::debug!(%error, identity = %job.identity.name(), "commit identity is not an AgentName");
            let global = parts.config.sandbox().mode();
            let any_override_active = parts
                .config
                .agents()
                .values()
                .any(|agent| agent.sandbox.is_some_and(|mode| mode != SandboxMode::Off))
                || parts
                    .config
                    .investigators()
                    .values()
                    .any(|investigator| investigator.sandbox.is_some_and(|mode| mode != SandboxMode::Off));
            (global == SandboxMode::Off && !any_override_active).then_some(SandboxMode::Off)
        }
    }
}

/// Refuses a sandboxed start whose account does not set the variables that move the CLI's state out of its default
/// directory, or sets one of them to a directory a run must not write.
///
/// Without the variable the CLI would write its default directory (`~/.claude`, ...), which holds the human's own
/// sessions and settings, so the run must not start. Only the account's own variables count: a value of the global
/// `[agent_env]` does not satisfy the account. A granted directory is refused when it overlaps a protected CLI directory,
/// both as written and through its symbolic links, because Landlock grants the inode the path leads to. The account is
/// named from the configuration of the agent; a run without an account names a placeholder instead.
async fn refuse_without_cli_variable(
    parts: &EngineParts,
    job: &RunJob,
    context: &ResolvedContext,
    run_env: &RunEnvironment,
) -> Result<(), RunError> {
    let account_env = account_variables(parts, context);
    let account = context
        .agent
        .as_ref()
        .and_then(|name| parts.config.account_of(name))
        .map_or_else(|| "NAME".to_owned(), ToString::to_string);
    let agent = context.agent_label.clone();
    if let Some((variable, path)) = missing_cli_state(job.cli, &account_env, run_env.home.as_path()) {
        return Err(RunError::SandboxCliVariableMissing {
            agent,
            account,
            variable,
            path,
        });
    }
    let protected = protected_cli_directories(run_env.home.as_path());
    let mut protected_resolved = Vec::with_capacity(protected.len());
    for dir in &protected {
        protected_resolved.push(resolve_through_links(dir).await?);
    }
    for (variable, granted) in cli_granted_paths(job.cli, &account_env) {
        let resolved = resolve_through_links(&granted).await?;
        let hits_protected = overlaps_any(&granted, &protected)
            || overlaps_any(&resolved, &protected)
            || overlaps_any(&resolved, &protected_resolved);
        if hits_protected {
            return Err(RunError::SandboxCliVariableOverlaps {
                agent,
                account,
                variable,
                path: granted,
            });
        }
    }
    Ok(())
}

/// The variables the agent's account sets, in its configuration and in the secrets (the secret wins).
///
/// The global `[agent_env]` is not read: a value of it cannot satisfy a missing account setting.
fn account_variables(parts: &EngineParts, context: &ResolvedContext) -> BTreeMap<EnvName, String> {
    let mut env = BTreeMap::new();
    let Some(account) = context.agent.as_ref().and_then(|name| parts.config.account_of(name)) else {
        return env;
    };
    if let Some(config) = parts.config.accounts().get(account) {
        for (name, value) in config.env() {
            env.insert(name.clone(), value.as_str().to_owned());
        }
    }
    if let Some(secrets) = parts.secrets.account_env().get(account) {
        for (name, secret) in secrets {
            env.insert(name.clone(), secret.expose().to_owned());
        }
    }
    env
}

/// Resolves `path` through its symbolic links: the longest existing ancestor is canonicalized and the rest is appended,
/// so a path that does not exist yet resolves to where it would be created.
///
/// # Errors
/// [`RunError::SandboxPathUnresolved`] when an existing part of the path cannot be inspected, or the path has no
/// existing ancestor.
async fn resolve_through_links(path: &Path) -> Result<PathBuf, RunError> {
    let mut existing = path.to_path_buf();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match tokio::fs::canonicalize(&existing).await {
            Ok(canonical) => return Ok(missing.iter().rev().fold(canonical, |acc, part| acc.join(part))),
            Err(source) if source.kind() == io::ErrorKind::NotFound => {
                let (Some(name), Some(parent)) = (existing.file_name(), existing.parent()) else {
                    return Err(RunError::SandboxPathUnresolved {
                        path: path.to_path_buf(),
                        source,
                    });
                };
                missing.push(name.to_os_string());
                existing = parent.to_path_buf();
            }
            Err(source) => {
                return Err(RunError::SandboxPathUnresolved {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    }
}

/// Creates missing CLI state directories and files that are granted in `writable` so Landlock can attach rules to
/// their inodes without granting the parent `HOME` directory.
async fn prepare_cli_state_paths(
    cli: CliKind,
    writable: &[AbsolutePath],
    home: &Path,
    effective_env: &BTreeMap<EnvName, String>,
) -> Result<(), RunError> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    match cli {
        CliKind::Claude => {
            if let Some(dir) = effective_env_path(effective_env, "CLAUDE_CONFIG_DIR") {
                dirs.push(dir);
            } else {
                dirs.push(home.join(".claude"));
                files.push(home.join(".claude.json"));
            }
        }
        CliKind::Codex => {
            dirs.push(effective_env_path(effective_env, "CODEX_HOME").unwrap_or_else(|| home.join(".codex")));
        }
        CliKind::Gemini => {
            // Agy ignores `GEMINI_CLI_HOME` and keeps its state in `~/.gemini` (#875).
            dirs.extend(cli_fixed_state(cli, home));
        }
        CliKind::Opencode => {
            dirs.push(
                effective_env_path(effective_env, "XDG_CONFIG_HOME")
                    .map_or_else(|| home.join(".config/opencode"), |p| p.join("opencode")),
            );
            dirs.push(
                effective_env_path(effective_env, "XDG_DATA_HOME")
                    .map_or_else(|| home.join(".local/share/opencode"), |p| p.join("opencode")),
            );
            dirs.push(
                effective_env_path(effective_env, "XDG_STATE_HOME")
                    .map_or_else(|| home.join(".local/state/opencode"), |p| p.join("opencode")),
            );
            if let Some(dir) = effective_env_path(effective_env, "OPENCODE_CONFIG_DIR") {
                dirs.push(dir);
            }
            dirs.push(home.join(".opencode"));
        }
    }

    for dir in dirs {
        if writable.iter().any(|allowed| allowed.as_path() == dir) {
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(|source| RunError::LayDown { path: dir, source })?;
        }
    }
    for file in files {
        if writable.iter().any(|allowed| allowed.as_path() == file) {
            match tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&file)
                .await
            {
                Ok(mut handle) => {
                    handle.write_all(b"{}\n").await.map_err(|source| RunError::LayDown {
                        path: file.clone(),
                        source,
                    })?;
                    handle
                        .flush()
                        .await
                        .map_err(|source| RunError::LayDown { path: file, source })?;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(RunError::LayDown { path: file, source }),
            }
        }
    }
    Ok(())
}

/// Returns `key` from `effective_env` as a [`PathBuf`] when it is non-empty and absolute.
fn effective_env_path(effective_env: &BTreeMap<EnvName, String>, key: &str) -> Option<PathBuf> {
    let (_, value) = effective_env.iter().find(|(name, _)| name.as_str() == key)?;
    let trimmed = value.trim();
    let path = PathBuf::from(trimmed);
    (!trimmed.is_empty() && path.is_absolute()).then_some(path)
}

/// Resolves the agent name, teammate places, and repository checkout from explicit daemon context or `state.json`.
async fn resolve_context(
    parts: &EngineParts,
    job: &RunJob,
    sandbox: Option<&SandboxRunContext>,
) -> Result<ResolvedContext, RunError> {
    if let Some(ctx) = sandbox {
        return Ok(ResolvedContext {
            agent: Some(ctx.agent.clone()),
            agent_label: ctx.agent.as_str().to_owned(),
            teammate_places: ctx.teammate_places.clone(),
            repo_checkout: ctx.repo_checkout.clone(),
            base_branch: ctx.base_branch.clone(),
        });
    }

    let state = parts.store.load().await.map_err(|source| RunError::State { source })?;
    if let Some(found) = state.find_task(&job.task) {
        let name_str = found.member.agent().name();
        let agent = match AgentName::from_str(name_str) {
            Ok(parsed) => Some(parsed),
            Err(error) => {
                // A participant name from state that does not parse as an AgentName falls back to global sandbox mode.
                tracing::debug!(%error, agent = name_str, "task participant is not an AgentName");
                None
            }
        };
        let teammate_places = collect_teammate_places(parts.store.home(), found.team, &job.task)?;
        return Ok(ResolvedContext {
            agent,
            agent_label: name_str.to_owned(),
            teammate_places,
            repo_checkout: None,
            base_branch: parts
                .config
                .repo(found.team.repo())
                .map(|repo| repo.base_branch.clone()),
        });
    }

    let agent = match AgentName::from_str(job.identity.name()) {
        Ok(parsed) => Some(parsed),
        Err(error) => {
            // Standalone runs without a state entry may use an arbitrary commit display name.
            tracing::debug!(%error, identity = %job.identity.name(), "commit identity is not an AgentName");
            None
        }
    };
    Ok(ResolvedContext {
        agent,
        agent_label: job.identity.name().to_owned(),
        teammate_places: Vec::new(),
        repo_checkout: None,
        base_branch: None,
    })
}

/// Collects read-only [`TeammatePlaces`] for every other task of `team`.
fn collect_teammate_places(home: &Home, team: &Team, self_task: &TaskId) -> Result<Vec<TeammatePlaces>, RunError> {
    let mut places = Vec::new();
    for member in team
        .crew()
        .roster()
        .into_iter()
        .map(|(_, member)| member)
        .chain(team.reviewers().iter())
    {
        if member.task() == self_task {
            continue;
        }
        places.push(TeammatePlaces {
            task_dir: absolute(&home.task_dir(member.task()))?,
            worktree: Some(absolute(&home.worktree_dir(team.repo(), member.task()))?),
        });
    }
    Ok(places)
}

/// The git common directory of the run's worktree as an absolute path, looked up once per start; `None` for a working
/// directory that is not a Git checkout (a non-code task), which has no ref store and no common directory to grant.
async fn common_dir_of(job: &RunJob, git: &crate::git::Git) -> Result<Option<AbsolutePath>, RunError> {
    match git.common_dir().await {
        Ok(path) => Ok(Some(absolute(&path)?)),
        Err(error) => {
            tracing::debug!(%error, dir = %job.working_dir.as_path().display(), "no git common dir for sandbox");
            Ok(None)
        }
    }
}

/// Makes the refs of a sandboxed run ready before its start, because the run cannot fetch or create them itself: the
/// directories of the agent's own branches exist, and `origin/<base>` and the run's branch (when origin has it) are
/// fetched into `refs/remotes/`, which the run cannot write. A worktree without a git common directory has no refs to prepare.
///
/// Returns the agent whose namespace holds the checked-out branch when it is not `agent` ([`foreign_branch_owner`]),
/// whose directories are created here as well.
async fn prepare_sandbox_refs(
    job: &RunJob,
    git: &crate::git::Git,
    agent: Option<&AgentName>,
    base: Option<&BranchName>,
    git_common_dir: Option<&AbsolutePath>,
) -> Result<Option<AgentName>, RunError> {
    // A non-code task has no ref store to prepare.
    let Some(common) = git_common_dir else {
        return Ok(None);
    };
    let branch = git.current_branch().await.map_err(|source| RunError::SandboxBranch {
        task: job.task.clone(),
        source,
    })?;
    let owner = foreign_branch_owner(agent, branch.as_ref());
    for name in agent.into_iter().chain(owner.as_ref()) {
        for root in [AGENT_BRANCH_REF_DIR, AGENT_BRANCH_LOG_DIR] {
            let path = common.as_path().join(root).join(name.as_str());
            tokio::fs::create_dir_all(path.join(KEEP_DIR))
                .await
                .map_err(|source| RunError::SandboxRefDir {
                    task: job.task.clone(),
                    path,
                    source,
                })?;
        }
    }
    for target in fetch_targets(base, branch) {
        // A failed fetch does not stop the run: a repository without `origin` (a local-only task) or an offline host
        // keeps the refs of its last fetch, and the run is told nothing it cannot check itself.
        let result = async {
            if Some(&target) != base && !git.remote_has_branch(&target).await? {
                tracing::debug!(task = %job.task, branch = %target, "branch is not on origin yet");
                return Ok(());
            }
            git.fetch(&target).await
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, task = %job.task, branch = %target, "fetch before a sandboxed start failed");
        }
    }
    Ok(owner)
}

/// The agent whose branch namespace (`agents/<owner>/...`) holds `branch`, when that owner is not `agent`.
///
/// `agent swap` keeps a task's branch under the name of the agent that started it (#860), and the run of the new agent
/// must still write that branch's ref and reflog. `None` for a branch outside `agents/`, a detached HEAD, or a branch in
/// the run's own namespace, which [`AGENT_BRANCH_REF_DIR`] already grants.
pub(super) fn foreign_branch_owner(agent: Option<&AgentName>, branch: Option<&BranchName>) -> Option<AgentName> {
    let rest = branch?.as_str().strip_prefix("agents/")?;
    let (owner, task) = rest.split_once('/')?;
    if task.is_empty() {
        return None;
    }
    let owner = AgentName::from_str(owner).ok()?;
    (agent != Some(&owner)).then_some(owner)
}

/// The ref and reflog directories of `owner`'s branch namespace, granted writable as places the harness computed.
///
/// They must not go through the filter of `[sandbox] extra_writable`: it refuses every place inside the repository's
/// checkout, where the git common directory of a linked worktree lies (#860).
fn branch_owner_places(
    common: Option<&AbsolutePath>,
    owner: Option<&AgentName>,
) -> Result<Vec<AbsolutePath>, RunError> {
    let (Some(common), Some(owner)) = (common, owner) else {
        return Ok(Vec::new());
    };
    [AGENT_BRANCH_REF_DIR, AGENT_BRANCH_LOG_DIR]
        .into_iter()
        .map(|root| absolute(&common.as_path().join(root).join(owner.as_str())))
        .collect()
}

/// The branches a sandboxed start fetches, each once: the base and the run's branch, which may be the same branch.
pub(super) fn fetch_targets(base: Option<&BranchName>, branch: Option<BranchName>) -> Vec<BranchName> {
    let mut targets: Vec<BranchName> = base.cloned().into_iter().collect();
    if let Some(branch) = branch.filter(|branch| !targets.contains(branch)) {
        targets.push(branch);
    }
    targets
}

/// Builds [`TaskPlaces`] for `job`, querying Git for the common and worktree admin directories when present.
async fn build_task_places(
    parts: &EngineParts,
    job: &RunJob,
    git: &crate::git::Git,
    context: &ResolvedContext,
    git_common_dir: Option<AbsolutePath>,
) -> Result<TaskPlaces, RunError> {
    if let Some(common) = &git_common_dir {
        relocate_packed_refs(job, common.as_path()).await;
    }
    let git_worktree_dir = match git.git_dir().await {
        Ok(path) => Some(absolute(&path)?),
        Err(error) => {
            // A non-code task has no git worktree admin directory to grant.
            tracing::debug!(%error, dir = %job.working_dir.as_path().display(), "no git dir for sandbox");
            None
        }
    };

    let repo_checkout = match &context.repo_checkout {
        Some(path) => Some(path.clone()),
        None => infer_repo_checkout(git_common_dir.as_ref(), &job.working_dir)?,
    };
    let bus_dir = AgentBus::new(
        parts.config.binaries().agentbus.clone(),
        parts.store.home().absolute_root().clone(),
    )
    .bus_dir();

    Ok(TaskPlaces {
        worktree: Some(job.working_dir.clone()),
        task_dir: absolute(&parts.store.home().task_dir(&job.task))?,
        git_common_dir,
        git_worktree_dir,
        repo_checkout,
        agent: context.agent.clone(),
        bus_dir: absolute(&bus_dir)?,
        teammate_places: context.teammate_places.clone(),
        teammate_entries: teammate_entries(&context.teammate_places).await?,
    })
}

/// Lists the entries of every teammate's task directory that a full-mode run may read. A directory grant would cover
/// the teammate's `tmp` and `cache`, and a symbolic link would be granted with its target, so neither is listed. A
/// teammate whose directory does not exist yet has no entries.
async fn teammate_entries(mates: &[TeammatePlaces]) -> Result<Vec<AbsolutePath>, RunError> {
    let mut entries = Vec::new();
    for mate in mates {
        let dir = mate.task_dir.as_path();
        let mut listing = match tokio::fs::read_dir(dir).await {
            Ok(listing) => listing,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(RunError::LayDown {
                    path: dir.to_path_buf(),
                    source,
                });
            }
        };
        while let Some(entry) = listing.next_entry().await.map_err(|source| RunError::LayDown {
            path: dir.to_path_buf(),
            source,
        })? {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| TASK_PRIVATE_DIRS.contains(&name))
            {
                continue;
            }
            let file_type = entry.file_type().await.map_err(|source| RunError::LayDown {
                path: entry.path(),
                source,
            })?;
            if file_type.is_symlink() {
                continue;
            }
            entries.push(absolute(&entry.path())?);
        }
    }
    Ok(entries)
}

/// Runs [`prepare_packed_refs`] off the async runtime and logs once when relocation did not complete.
async fn relocate_packed_refs(job: &RunJob, common: &Path) {
    let common_owned = common.to_path_buf();
    let outcome = match tokio::task::spawn_blocking(move || prepare_packed_refs(&common_owned)).await {
        Ok(outcome) => outcome,
        Err(error) => {
            tracing::warn!(
                event = LogEvent::PackedRefsNotRelocated.as_str(),
                task = %job.task,
                run = %job.run,
                common = %common.display(),
                reason = "task_failed",
                error = %error,
                "packed-refs relocation task failed"
            );
            return;
        }
    };
    match outcome {
        PackedRefsOutcome::Ready => {}
        PackedRefsOutcome::Busy => {
            tracing::warn!(
                event = LogEvent::PackedRefsNotRelocated.as_str(),
                task = %job.task,
                run = %job.run,
                common = %common.display(),
                reason = "busy",
                "packed-refs could not be relocated because packed-refs.lock exists"
            );
        }
        PackedRefsOutcome::Unexpected => {
            tracing::warn!(
                event = LogEvent::PackedRefsNotRelocated.as_str(),
                task = %job.task,
                run = %job.run,
                common = %common.display(),
                reason = "unexpected",
                "packed-refs could not be relocated because it is an unexpected file type or symlink"
            );
        }
        PackedRefsOutcome::Failed { operation, source } => {
            tracing::warn!(
                event = LogEvent::PackedRefsNotRelocated.as_str(),
                task = %job.task,
                run = %job.run,
                common = %common.display(),
                reason = "io_error",
                operation,
                error = %error_chain(&source),
                "packed-refs could not be relocated"
            );
        }
    }
}

/// Infers the repository's main checkout when `git_common_dir` is `<checkout>/.git` and differs from `worktree`.
fn infer_repo_checkout(
    git_common_dir: Option<&AbsolutePath>,
    worktree: &AbsolutePath,
) -> Result<Option<AbsolutePath>, RunError> {
    let Some(common) = git_common_dir else {
        return Ok(None);
    };
    if common.as_path().file_name().and_then(|name| name.to_str()) != Some(".git") {
        return Ok(None);
    }
    let Some(parent) = common.as_path().parent() else {
        return Ok(None);
    };
    if parent == worktree.as_path() {
        return Ok(None);
    }
    absolute(parent).map(Some)
}

/// Builds [`RunEnvironment`] from the run's environment variables, host `HOME`/`TMPDIR`, `PATH`, and configured
/// binaries.
async fn build_run_environment(
    parts: &EngineParts,
    job: &RunJob,
    process: &ProcessSpec,
    temp_dir: AbsolutePath,
) -> Result<RunEnvironment, RunError> {
    let home = resolve_env_path(process, "HOME", std::env::var_os("HOME").map(PathBuf::from))?
        .ok_or_else(|| RunError::SandboxHomeMissing { task: job.task.clone() })?;

    let raw_path_dirs = agent_path_directories(parts.agent_binary_dir.as_path(), &parts.config.binaries().agent_path);
    let mut path_dirs = Vec::with_capacity(raw_path_dirs.len());
    for dir in &raw_path_dirs {
        path_dirs.push(absolute(dir)?);
    }

    let resolved_binaries = resolve_configured_binaries(parts, process, &raw_path_dirs).await?;

    Ok(RunEnvironment {
        home,
        agents_home: parts.store.home().absolute_root().clone(),
        temp_dir,
        path_dirs,
        resolved_binaries,
    })
}

/// Reads `key` from `process.env`, falling back to `fallback`, and validates it as an [`AbsolutePath`].
fn resolve_env_path(
    process: &ProcessSpec,
    key: &'static str,
    fallback: Option<PathBuf>,
) -> Result<Option<AbsolutePath>, RunError> {
    let key_name = env_name(key)?;
    if let Some(value) = process.env.get(&key_name) {
        return absolute(Path::new(value)).map(Some);
    }
    fallback.map(|path| absolute(&path)).transpose()
}

/// Resolves symlinks for every configured binary in `[binaries]`, the `agent` executable, and `process.program`.
async fn resolve_configured_binaries(
    parts: &EngineParts,
    process: &ProcessSpec,
    path_dirs: &[&Path],
) -> Result<Vec<AbsolutePath>, RunError> {
    let binaries = parts.config.binaries();
    let mut candidates: Vec<&Path> = vec![
        binaries.claude.as_path(),
        binaries.codex.as_path(),
        binaries.agy.as_path(),
        binaries.opencode.as_path(),
        binaries.agentbus.as_path(),
        process.program.as_path(),
    ];
    if let Some(serena) = &binaries.serena {
        candidates.push(serena.as_path());
    }
    let agent_bin = parts.agent_binary_dir.as_path().join(AGENT_PROGRAM);
    candidates.push(agent_bin.as_path());

    let inherited_path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|raw| std::env::split_paths(&raw).collect())
        .unwrap_or_default();

    let mut resolved = Vec::new();
    for candidate in candidates {
        let located = locate_binary(candidate, path_dirs, &inherited_path);
        let Some(found) = located else {
            continue;
        };
        match tokio::fs::canonicalize(&found).await {
            Ok(canonical) => resolved.push(absolute(&canonical)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                // An unreadable optional binary (e.g. an uninstalled CLI) is skipped; if it is the target CLI, exec
                // reports the exact OS error.
                tracing::debug!(%error, path = %found.display(), "cannot canonicalize binary for sandbox");
            }
        }
    }
    Ok(resolved)
}

/// Locates `program` directly if absolute, or in `path_dirs` followed by `inherited_path` if bare.
fn locate_binary(program: &Path, path_dirs: &[&Path], inherited_path: &[PathBuf]) -> Option<PathBuf> {
    if program.is_absolute() {
        return Some(program.to_path_buf());
    }
    for dir in path_dirs {
        let joined = dir.join(program);
        if joined.is_file() {
            return Some(joined);
        }
    }
    for dir in inherited_path {
        let joined = dir.join(program);
        if joined.is_file() {
            return Some(joined);
        }
    }
    None
}

/// Rewrites `process` to invoke `agent sandbox-exec [--cgroup <dir>] [--rules <rules_path>] -- <program> <args...>`.
///
/// When `rules_path` is `Some`, also removes `DBUS_SESSION_BUS_ADDRESS` from `process.env` and disables git automatic
/// maintenance. When both `rules_path` and `cgroup_dir` are `None`, `process` is left unchanged.
fn wrap_process_spec(
    parts: &EngineParts,
    rules_path: Option<&Path>,
    cgroup_dir: Option<&Path>,
    process: &mut ProcessSpec,
) -> Result<(), RunError> {
    if rules_path.is_none() && cgroup_dir.is_none() {
        return Ok(());
    }
    let agent_bin = parts.agent_binary_dir.as_path().join(AGENT_PROGRAM);
    let wrapper = Program::from_str(utf8(&agent_bin)?).map_err(|source| RunError::SandboxProgram {
        path: agent_bin,
        source,
    })?;
    let original_program = std::mem::replace(&mut process.program, wrapper);
    let original_args = std::mem::take(&mut process.args);

    let mut wrapped_args = Vec::with_capacity(original_args.len().saturating_add(7));
    wrapped_args.push(SANDBOX_EXEC_SUBCOMMAND.to_owned());
    if let Some(dir) = cgroup_dir {
        wrapped_args.push("--cgroup".to_owned());
        wrapped_args.push(utf8(dir)?.to_owned());
    }
    if let Some(rules) = rules_path {
        wrapped_args.push("--rules".to_owned());
        wrapped_args.push(utf8(rules)?.to_owned());
    }
    wrapped_args.push("--".to_owned());
    wrapped_args.push(utf8(original_program.as_path())?.to_owned());
    wrapped_args.extend(original_args);
    process.args = wrapped_args;

    if rules_path.is_some() {
        let dbus_key = env_name(STRIPPED_DBUS_ENV)?;
        process.env.remove(&dbus_key);
        // The top level of the git directory is read-only in a sandbox, and git's automatic maintenance after a commit
        // would try to write `packed-refs` there (#760).
        add_git_config(&mut process.env, "maintenance.auto", "false")?;
    }
    Ok(())
}

mod hosted;
mod reader;
#[cfg(test)]
mod tests;
