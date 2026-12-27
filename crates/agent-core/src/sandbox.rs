//! Pure computation of Landlock sandbox places (`sandbox-rules.json`) for one agent run.
//!
//! Nothing here touches the filesystem or kernel: the caller passes the task's paths, the agent's configuration, and
//! the run's environment, and receives the portable rules specification consumed by `agent sandbox-exec`.

mod elf;
pub use elf::{ElfInterpreterError, elf_interpreter};
mod reader;
pub use reader::{ReaderPlaces, reader_rules_for_places};

mod toolchain;
pub use toolchain::{ToolchainParseError, requested_rust_toolchain};

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::config::{AbsolutePath, EnvName, SandboxMode, SandboxPath};
use crate::ids::{AgentName, SupervisorName};
use crate::kinds::CliKind;

/// Schema version written into `sandbox-rules.json` (shared contract with `agent-runtime::sandbox`).
pub const SANDBOX_RULES_VERSION: u32 = 1;

/// Schema version supporting exact executable-file grants.
const EXECUTABLE_RULES_VERSION: u32 = 2;

/// Subdirectory of the repository's git common directory that a sandboxed run may write, for new objects. Refs and
/// reflogs are not granted as a whole: all worktrees share one ref store, so a run could move any branch, the base's
/// remote ref or the harness's refs (see [`AGENT_BRANCH_REF_DIR`]). `config`, `hooks`, `info`, `packed-refs.d` and the
/// top-level directory itself stay read-only: a run cannot plant hooks, `core.fsmonitor` or rewrite every packed ref.
const WRITABLE_GIT_OBJECTS_SUBDIR: &str = "objects";

/// The ref directory of the agents' own branches, relative to the git common directory: a run of agent `<agent>` may
/// write `refs/heads/agents/<agent>/` only (its branches are `agents/<agent>/<task>`).
pub const AGENT_BRANCH_REF_DIR: &str = "refs/heads/agents";

/// The reflog directory matching [`AGENT_BRANCH_REF_DIR`], relative to the git common directory.
pub const AGENT_BRANCH_LOG_DIR: &str = "logs/refs/heads/agents";

/// Shared build caches and toolchains that no sandboxed run may modify.
const SHARED_BUILD_CACHE_DIRS: &[&str] = &[".cargo", ".rustup", "go", ".cache"];

/// The private subdirectories of a task directory (`tmp` for the run's temporary files, `cache` for Serena's home and
/// the build caches). A run may use its own, never another task's: no teammate entry with one of these names is granted.
pub const TASK_PRIVATE_DIRS: &[&str] = &["tmp", "cache"];

/// Environment names and task-relative cache paths, shared with the launcher's directory preparation.
/// Each path is relative to the task's `cache` directory; account and secret variables cannot override it.
pub const TASK_BUILD_CACHES: &[(&str, &str)] = &[
    ("CARGO_HOME", "cargo"),
    ("GOPATH", "go"),
    ("GOMODCACHE", "go/pkg/mod"),
    ("GOCACHE", "go-build"),
    ("XDG_CACHE_HOME", "xdg"),
];

/// Terminal and null device paths writable in every sandboxed mode.
const TERMINAL_DEVICES: &[&str] = &["/dev/null", "/dev/tty", "/dev/pts", "/dev/ptmx"];

/// System directories granted read-only in `full` mode (the runtime skips any that do not exist on the host).
///
/// `/run` is not granted as a whole: it encloses `ABSOLUTE_SECRET_DIRS` (`/run/secrets`, the mounted git token)
/// and `/run/user` (per-user runtime state with e.g. Podman registry logins), which must stay unreadable. Only
/// the subdirectories below are listed, so DNS and service lookups keep working.
const SYSTEM_DIRECTORIES: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/etc",
    "/opt",
    "/proc",
    "/sys",
    "/dev",
    "/run/systemd",
    "/run/resolvconf",
    "/run/NetworkManager",
    "/run/dbus",
    "/run/lock",
    "/var",
    "/snap",
];

/// Entries under `AGENTS_HOME` that in-run commands (`agent gate`, `agent guard-commit`, `agent _delegation-check`)
/// read in `full` mode. `run-config` is a directory so a replaced `run-config/agents.toml` stays readable; neither
/// `secrets.toml` nor `worktrees/` is included.
const AGENTS_HOME_READABLE_ENTRIES: &[&str] = &["run-config", "agent.sock", "prompts"];

/// Subdirectories under `HOME` that hold user secrets and must never be returned (nor any ancestor of them).
const HOME_SECRET_DIRS: &[&str] = &[".ssh", ".gnupg", ".config/gh"];

/// Absolute secret paths outside `HOME` that must never be returned (nor any ancestor of them).
///
/// The container installation mounts its git token as a Podman secret at `/run/secrets`, so a `full`
/// sandbox must not be able to resolve it.
const ABSOLUTE_SECRET_DIRS: &[&str] = &["/run/secrets"];

/// Optional kernel-version-dependent protection requested in `sandbox-rules.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxScope {
    /// Restrict sending signals to processes outside the sandbox (`LANDLOCK_SCOPE_SIGNAL`).
    Signals,
    /// Restrict connecting to abstract UNIX domain sockets outside the sandbox
    /// (`LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET`).
    AbstractSockets,
    /// Restrict connecting to pathname UNIX domain sockets outside the allowed paths
    /// (`LANDLOCK_ACCESS_FS_RESOLVE_UNIX`, requested in `full` mode or for connect-only places).
    UnixPaths,
}

impl SandboxScope {
    /// Canonical lowercase name used in `sandbox-rules.json`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Signals => "signals",
            Self::AbstractSockets => "abstract_sockets",
            Self::UnixPaths => "unix_paths",
        }
    }
}

/// Portable `sandbox-rules.json` specification for one sandboxed run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SandboxRules {
    /// Schema version: legacy unless version-2 grants are attached.
    version: u32,
    /// Deduplicated absolute paths writable (and readable) with everything beneath them.
    writable: Vec<AbsolutePath>,
    /// Places granting writes without execute or removal rights; empty preserves legacy JSON.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    writable_no_remove: Vec<AbsolutePath>,
    /// `None` (`null` in JSON) leaves reading unrestricted (`writes` mode); `Some` restricts reading and executing to
    /// these paths plus `writable` (`full` mode).
    readable: Option<Vec<AbsolutePath>>,
    /// Exact executable files when present; absent preserves legacy execution rights.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    executable: Option<Vec<AbsolutePath>>,
    /// Requested optional kernel scopes.
    scopes: Vec<SandboxScope>,
    /// Socket paths that grant connection permission without read or write access.
    connectable: Vec<AbsolutePath>,
    /// The entries of `readable` that come from teammates' task directories. They are a subset of `readable`, opened
    /// by the runtime without following a link, so a teammate that replaces one with a link after the listing gets
    /// nothing granted for it. Empty in `writes` mode and when no teammate entry is granted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    teammate_readable: Vec<AbsolutePath>,
}

impl SandboxRules {
    /// Adds places writable without execute or removal rights using schema version 2.
    #[must_use]
    pub fn with_writable_no_remove(mut self, places: Vec<AbsolutePath>) -> Self {
        if !places.is_empty() {
            self.version = EXECUTABLE_RULES_VERSION;
        }
        self.writable_no_remove = places;
        self
    }

    /// Places writable without execute or removal rights.
    #[must_use]
    pub fn writable_no_remove(&self) -> &[AbsolutePath] {
        &self.writable_no_remove
    }

    /// Restricts execution to the listed files using schema version 2.
    #[must_use]
    pub fn with_executable(mut self, programs: Vec<AbsolutePath>) -> Self {
        self.version = EXECUTABLE_RULES_VERSION;
        self.executable = Some(programs);
        self
    }

    /// Removes an exact place after moving its service outside the sandbox.
    #[must_use]
    pub fn without_place(mut self, path: &Path) -> Self {
        self.writable.retain(|entry| entry.as_path() != path);
        self.writable_no_remove.retain(|entry| entry.as_path() != path);
        if let Some(readable) = &mut self.readable {
            readable.retain(|entry| entry.as_path() != path);
        }
        self.teammate_readable.retain(|entry| entry.as_path() != path);
        self
    }

    /// Adds a writable place that the harness computed itself, such as the ref namespace of the agent that owns a
    /// swapped task's branch (#860), without the filter of user-supplied paths: that filter refuses everything inside
    /// the repository's checkout, where the git common directory usually lies. Never pass a configured path here.
    #[must_use]
    pub fn with_trusted_writable(mut self, place: AbsolutePath) -> Self {
        if !self.writable.contains(&place) {
            self.writable.push(place);
        }
        self
    }

    /// Adds a socket that the run may connect to without granting file access.
    #[must_use]
    pub fn with_connectable(mut self, socket: AbsolutePath) -> Self {
        if !self.connectable.contains(&socket) {
            self.connectable.push(socket);
        }
        if self.readable.is_some() && !self.scopes.contains(&SandboxScope::UnixPaths) {
            self.scopes.push(SandboxScope::UnixPaths);
        }
        self
    }

    /// Socket places that grant connection permission without file access.
    #[must_use]
    pub fn connectable(&self) -> &[AbsolutePath] {
        &self.connectable
    }

    /// Teammate entries granted readable that the runtime must open without following a link.
    #[must_use]
    pub fn teammate_readable(&self) -> &[AbsolutePath] {
        &self.teammate_readable
    }

    /// Schema version of the rules document.
    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// Writable (and readable) absolute paths.
    #[must_use]
    pub fn writable(&self) -> &[AbsolutePath] {
        &self.writable
    }

    /// Readable (and executable) absolute paths in `full` mode, or `None` in `writes` mode.
    #[must_use]
    pub fn readable(&self) -> Option<&[AbsolutePath]> {
        self.readable.as_deref()
    }

    /// Requested optional kernel scopes.
    #[must_use]
    pub fn scopes(&self) -> &[SandboxScope] {
        &self.scopes
    }
}

/// Read-only places of another task of the same team (or, for a pool worker, its requester's task).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeammatePlaces {
    /// The other task's directory under `AGENTS_HOME/tasks/`.
    pub task_dir: AbsolutePath,
    /// The other task's worktree, if it has one.
    pub worktree: Option<AbsolutePath>,
}

/// Task-specific filesystem places passed to [`sandbox_rules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskPlaces {
    /// The task's own worktree, if it has one (`None` for a task without code, such as a reviewer or investigator).
    pub worktree: Option<AbsolutePath>,
    /// The task's directory (`AGENTS_HOME/tasks/<task>/`).
    pub task_dir: AbsolutePath,
    /// The repository's git common directory (e.g. `<repo>/.git`), if the task has a worktree. Only its `objects/`
    /// and the branch directories of `agent` become writable; the common directory itself is read-only in `full` mode.
    pub git_common_dir: Option<AbsolutePath>,
    /// The agent whose sandboxed run this is: its own branches (`agents/<agent>/...`) are the only refs it may write.
    /// `None` for a task without an agent name from the configuration: no ref directory is granted then.
    pub agent: Option<AgentName>,
    /// The worktree's own git admin directory (e.g. `<repo>/.git/worktrees/<name>`), if the task has a worktree.
    pub git_worktree_dir: Option<AbsolutePath>,
    /// The repository's main checkout outside its git directory, if any; never granted readable or writable.
    pub repo_checkout: Option<AbsolutePath>,
    /// The shared bus directory (`AGENTS_HOME/bus/`).
    pub bus_dir: AbsolutePath,
    /// Worktrees of other tasks of the same team, granted read-only in `full` mode; their task directories are not
    /// granted as a whole, only the entries listed in `teammate_entries`. For a pool worker
    /// from outside the team, the caller passes the requester's worktree and task directory here.
    pub teammate_places: Vec<TeammatePlaces>,
    /// Entries of the teammates' task directories, listed by the runtime at the start of the run, granted read-only in
    /// `full` mode in place of the directories themselves: a directory grant would also expose the teammate's `tmp`
    /// and `cache`, which Landlock cannot carve out again. [`sandbox_rules`] grants only entries that are direct
    /// children of a teammate's task directory and are not one of [`TASK_PRIVATE_DIRS`]; the granted ones are also
    /// listed apart in [`SandboxRules::teammate_readable`], so the runtime can open exactly those without following a link.
    pub teammate_entries: Vec<AbsolutePath>,
}

/// Agent-specific sandbox settings passed to [`sandbox_rules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSandboxConfig {
    /// Which model CLI the agent runs.
    pub cli: CliKind,
    /// Effective sandbox mode for this agent (after applying any per-agent override).
    pub mode: SandboxMode,
    /// Additional writable paths from `[sandbox] extra_writable`.
    pub extra_writable: Vec<SandboxPath>,
    /// Additional readable paths from `[sandbox] extra_readable`.
    pub extra_readable: Vec<SandboxPath>,
    /// Account environment variables for the run (e.g. `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_*`).
    pub account_env: BTreeMap<EnvName, String>,
    /// SSH signing key from `[git] signing_key`, if configured; both the key and its `.pub` become readable in `full`
    /// mode even when stored inside `~/.ssh`.
    pub signing_key: Option<AbsolutePath>,
}

/// Host and run environment paths passed to [`sandbox_rules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEnvironment {
    /// The user's `HOME` directory.
    pub home: AbsolutePath,
    /// The `AGENTS_HOME` directory of this installation.
    pub agents_home: AbsolutePath,
    /// The run's temporary directory (`TMPDIR`): the task's own private socket directory under the daemon's temporary
    /// root, granted writable to this run only.
    pub temp_dir: AbsolutePath,
    /// Every directory in the run's `PATH`.
    pub path_dirs: Vec<AbsolutePath>,
    /// Resolved paths (symlinks followed) of configured binaries from `[binaries]`.
    pub resolved_binaries: Vec<AbsolutePath>,
}

/// Computes the portable `sandbox-rules.json` specification for one run, or `None` when `agent.mode` is
/// [`SandboxMode::Off`].
#[must_use]
pub fn sandbox_rules(task: &TaskPlaces, agent: &AgentSandboxConfig, env: &RunEnvironment) -> Option<SandboxRules> {
    let full = match agent.mode {
        SandboxMode::Off => return None,
        SandboxMode::Writes => false,
        SandboxMode::Full => true,
    };

    let filter = SafetyFilter::new(task, env);
    let writable = build_writable(task, agent, env, &filter);
    let (readable, scopes, teammate_readable) = if full {
        (
            Some(build_readable(task, agent, env, &filter)),
            vec![
                SandboxScope::Signals,
                SandboxScope::AbstractSockets,
                SandboxScope::UnixPaths,
            ],
            teammate_entry_grants(task, &filter),
        )
    } else {
        (
            None,
            vec![SandboxScope::Signals, SandboxScope::AbstractSockets],
            Vec::new(),
        )
    };

    Some(SandboxRules {
        version: SANDBOX_RULES_VERSION,
        executable: None,
        writable_no_remove: Vec::new(),
        writable,
        readable,
        scopes,
        connectable: Vec::new(),
        teammate_readable,
    })
}

/// Filesystem places writable during verification of a committed tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationPlaces {
    /// Checkout, rules file and build directories belonging to this verification.
    pub directory: AbsolutePath,
    /// Fresh temporary directory on the daemon's temporary filesystem.
    pub temporary: AbsolutePath,
    /// Machine-wide test lock, its queue directory and its progress file.
    pub test_lock: [AbsolutePath; 3],
    /// Null device used by build tools without granting access to other devices.
    pub null_device: AbsolutePath,
}

/// Restricts verification writes to its own files and the machine's test lock.
///
/// Reads and network access remain unrestricted. The runtime activates requested scopes supported by the kernel
/// and valid for write-only mode; pathname socket connections remain unrestricted.
#[must_use]
pub fn verification_rules(places: &VerificationPlaces) -> SandboxRules {
    let mut writable = vec![
        places.directory.clone(),
        places.temporary.clone(),
        places.null_device.clone(),
    ];
    writable.extend(places.test_lock.iter().cloned());
    SandboxRules {
        version: SANDBOX_RULES_VERSION,
        executable: None,
        writable_no_remove: Vec::new(),
        writable,
        readable: None,
        scopes: vec![
            SandboxScope::Signals,
            SandboxScope::AbstractSockets,
            SandboxScope::UnixPaths,
        ],
        connectable: Vec::new(),
        teammate_readable: Vec::new(),
    }
}

#[cfg(test)]
mod verification_tests;

/// The run's private directory for its sockets and temporary files: `<socket root>/<task name>`, granted writable to
/// this run only; `None` when the task directory has no name.
#[must_use]
pub fn cli_socket_dir(task_dir: &AbsolutePath) -> Option<PathBuf> {
    cli_socket_dir_in(&cli_socket_root(), task_dir)
}

/// The run's private directory for its sockets and temporary files under `socket_root`: `None` when `task_dir` has no
/// name.
#[must_use]
pub fn cli_socket_dir_in(socket_root: &Path, task_dir: &AbsolutePath) -> Option<PathBuf> {
    let name = task_dir.as_path().file_name()?;
    Some(socket_root.join(name))
}

/// Root of the private directories of all tasks for a daemon whose temporary directory is `temp_dir`: `<temp_dir>/tam`.
/// Derived from the daemon's own temporary directory, so a nested daemon under the gate writes only where its
/// verification may write, and the daemon in production keeps `/tmp/tam`. Short, so that a run's temporary directory
/// leaves room for a daemon socket path.
#[must_use]
pub fn cli_socket_root_in(temp_dir: &Path) -> PathBuf {
    temp_dir.join("tam")
}

/// The root of the CLI socket directories of this daemon: [`cli_socket_root_in`] of its temporary directory, which is
/// `$TMPDIR` or `/tmp`. The daemon creates it private before a run starts and grants neither verifications nor runs
/// the root: only a run's own task directory.
#[must_use]
pub fn cli_socket_root() -> PathBuf {
    cli_socket_root_in(&std::env::temp_dir())
}

/// Builds the deduplicated list of writable paths for both `writes` and `full` modes.
fn build_writable(
    task: &TaskPlaces,
    agent: &AgentSandboxConfig,
    env: &RunEnvironment,
    filter: &SafetyFilter,
) -> Vec<AbsolutePath> {
    let mut out = PathList::default();
    if let Some(worktree) = &task.worktree {
        out.push_trusted(worktree.as_path());
    }
    // This grant covers private caches. Separate cache grants would follow symlinks outside the
    // task directory and could make shared build inputs writable.
    out.push_trusted(task.task_dir.as_path());
    if let Some(git_common) = &task.git_common_dir {
        out.push_trusted(&git_common.as_path().join(WRITABLE_GIT_OBJECTS_SUBDIR));
        if let Some(agent) = &task.agent {
            out.push_trusted(&git_common.as_path().join(AGENT_BRANCH_REF_DIR).join(agent.as_str()));
            out.push_trusted(&git_common.as_path().join(AGENT_BRANCH_LOG_DIR).join(agent.as_str()));
        }
    }
    if let Some(git_worktree) = &task.git_worktree_dir {
        out.push_trusted(git_worktree.as_path());
    }
    out.push_trusted(task.bus_dir.as_path());

    add_cli_dirs(&mut out, agent, filter, env.home.as_path());
    if let Some(dir) = cli_socket_dir(&task.task_dir) {
        out.push_trusted(&dir);
    }
    for dev in TERMINAL_DEVICES {
        out.push_trusted(Path::new(dev));
    }
    for extra in &agent.extra_writable {
        match extra.resolve(&env.home) {
            Ok(resolved) if filter.allows_writable(resolved.as_path()) => {
                out.push_trusted(resolved.as_path());
            }
            // Refused by safety filter, or unresolvable (already rejected at config load by check_sandbox_paths).
            Ok(_) | Err(_) => {}
        }
    }
    out.into_vec()
}

/// Adds the session/login directories of `agent.cli`: those its account environment redirects, and its fixed state.
///
/// The default directory of a CLI that a variable moves is never granted: a run without the variable is refused before
/// its rules are built, and a variable that points into a protected directory is refused as well (see
/// [`protected_cli_directories`]). A CLI that no variable moves (agy, `gemini`) is granted its fixed directory, which
/// is a protected directory for every other CLI: it bypasses the filter for that CLI's own runs only (see
/// [`cli_fixed_state`]).
fn add_cli_dirs(out: &mut PathList, agent: &AgentSandboxConfig, filter: &SafetyFilter, home: &Path) {
    for (_, path) in cli_granted_paths(agent.cli, &agent.account_env) {
        if filter.allows_writable(&path) {
            out.push_trusted(&path);
        }
    }
    for path in cli_fixed_state(agent.cli, home) {
        out.push_trusted(&path);
    }
}

/// A variable of a CLI that moves its session or login state out of its default directory, with that default.
///
/// The default is relative to `HOME`. Opencode keeps its state in three XDG directories, each of which a run must
/// redirect. Agy (`gemini`) has no such variable: it always uses `~/.gemini` (see [`CLI_FIXED_STATE`]).
const CLI_STATE_VARIABLES: &[(CliKind, &str, &str)] = &[
    (CliKind::Claude, "CLAUDE_CONFIG_DIR", ".claude"),
    (CliKind::Codex, "CODEX_HOME", ".codex"),
    (CliKind::Opencode, "XDG_CONFIG_HOME", ".config/opencode"),
    (CliKind::Opencode, "XDG_DATA_HOME", ".local/share/opencode"),
    (CliKind::Opencode, "XDG_STATE_HOME", ".local/state/opencode"),
];

/// A directory under `HOME` that a CLI always uses for its session and login state, because no variable moves it.
///
/// Agy (`gemini`) ignores `GEMINI_CLI_HOME` and keeps its installation ID, login and sessions in
/// `~/.gemini/antigravity-cli` (#875). All gemini accounts of a host therefore share this directory.
const CLI_FIXED_STATE: &[(CliKind, &str)] = &[(CliKind::Gemini, ".gemini")];

/// The directories under `home` that a run of `cli` always writes, because no variable moves them.
///
/// A sandboxed run of `cli` is granted them writable although they are protected CLI directories: they are protected
/// from the runs of every other CLI only.
#[must_use]
pub fn cli_fixed_state(cli: CliKind, home: &Path) -> Vec<PathBuf> {
    let home = normalize_lexical(home);
    CLI_FIXED_STATE
        .iter()
        .filter(|(kind, _)| *kind == cli)
        .map(|(_, rel)| home.join(rel))
        .collect()
}

/// A variable of a CLI that a run may use for a directory of its own, without a default to be missing.
const CLI_OPTIONAL_VARIABLES: &[(CliKind, &str)] = &[(CliKind::Opencode, "OPENCODE_CONFIG_DIR")];

/// Names the first variable a sandboxed run of `cli` needs in its account environment, with the default directory the
/// CLI would write without it, or `None` when all are set.
///
/// A run without these variables would write the CLI's default directory, which the run must never write; the
/// runtime refuses to start such a run and names the variable and the directory in the message.
#[must_use]
pub fn missing_cli_state(
    cli: CliKind,
    account_env: &BTreeMap<EnvName, String>,
    home: &Path,
) -> Option<(&'static str, PathBuf)> {
    CLI_STATE_VARIABLES
        .iter()
        .filter(|(kind, _, _)| *kind == cli)
        .find(|(_, name, _)| account_env_path(account_env, name).is_none())
        .map(|(_, name, default)| (*name, home.join(default)))
}

/// Names the first variable a sandboxed run of `cli` needs in its account environment, or `None` when all are set.
///
/// See [`missing_cli_state`], which also names the default directory.
#[must_use]
pub fn missing_cli_variable(cli: CliKind, account_env: &BTreeMap<EnvName, String>) -> Option<&'static str> {
    // The home only builds the directory of the answer, which this function does not return.
    missing_cli_state(cli, account_env, Path::new("")).map(|(name, _)| name)
}

/// The directories a run of `cli` is granted through its account variables, with the variable that names each one.
///
/// Opencode's XDG variables name the parent of the directory the CLI uses, so the granted path is that parent's
/// `opencode` directory. A variable whose value is not an absolute path grants nothing.
#[must_use]
pub fn cli_granted_paths(cli: CliKind, account_env: &BTreeMap<EnvName, String>) -> Vec<(&'static str, PathBuf)> {
    let state = CLI_STATE_VARIABLES
        .iter()
        .filter(|(kind, _, _)| *kind == cli)
        .map(|(_, name, _)| *name);
    let optional = CLI_OPTIONAL_VARIABLES
        .iter()
        .filter(|(kind, _)| *kind == cli)
        .map(|(_, name)| *name);
    state
        .chain(optional)
        .filter_map(|name| {
            let dir = account_env_path(account_env, name)?;
            let granted = if name.starts_with("XDG_") {
                dir.join("opencode")
            } else {
                dir
            };
            Some((name, granted))
        })
        .collect()
}

/// The directories a CLI writes when no variable moves them: a sandboxed run never writes these, and no grant may
/// overlap them (not by a variable, not by an extra writable path, and not by a symbolic link: the runtime resolves
/// the granted paths before it starts a run). The one exception is a CLI's own fixed state ([`cli_fixed_state`]),
/// granted to the runs of that CLI only.
///
/// The list holds the session and login directories of each CLI, the Claude state file beside them, and `~/.opencode`,
/// which holds the opencode binary.
#[must_use]
pub fn protected_cli_directories(home: &Path) -> Vec<PathBuf> {
    let home = normalize_lexical(home);
    [
        ".claude",
        ".claude.json",
        ".codex",
        ".gemini",
        ".config/opencode",
        ".local/share/opencode",
        ".local/state/opencode",
        ".opencode",
    ]
    .iter()
    .map(|rel| home.join(rel))
    .collect()
}

/// Whether `path` is equal to, inside, or an ancestor of one of `others`, comparing normalized paths.
#[must_use]
pub fn overlaps_any(path: &Path, others: &[PathBuf]) -> bool {
    let path = normalize_lexical(path);
    others.iter().any(|other| overlaps(&path, &normalize_lexical(other)))
}

/// Builds the deduplicated list of read-only paths for `full` mode.
fn build_readable(
    task: &TaskPlaces,
    agent: &AgentSandboxConfig,
    env: &RunEnvironment,
    filter: &SafetyFilter,
) -> Vec<AbsolutePath> {
    let mut out = PathList::default();
    for sys in SYSTEM_DIRECTORIES {
        let path = Path::new(sys);
        if filter.allows_system_dir(path) {
            out.push_trusted(path);
        }
    }
    if let Some(git_common) = &task.git_common_dir {
        out.push_trusted(git_common.as_path());
    }
    for rel in [".cargo", ".rustup"] {
        let path = env.home.as_path().join(rel);
        if filter.allows_general(&path) {
            out.push_trusted(&path);
        }
    }
    // The opencode binary lives in `~/.opencode`: a run reads it but must never write it.
    if matches!(agent.cli, CliKind::Opencode) {
        let binary_dir = env.home.as_path().join(".opencode");
        if filter.allows_general(&binary_dir) {
            out.push_trusted(&binary_dir);
        }
    }
    for dir in &env.path_dirs {
        if filter.allows_general(dir.as_path()) {
            out.push_trusted(dir.as_path());
        }
    }
    for bin in &env.resolved_binaries {
        let norm = normalize_lexical(bin.as_path());
        if let Some(parent) = norm.parent() {
            if filter.allows_general(parent) {
                out.push_trusted(parent);
            }
            if let Some(grandparent) = parent.parent()
                && filter.allows_general(grandparent)
            {
                out.push_trusted(grandparent);
            }
        }
    }
    for mate in &task.teammate_places {
        if let Some(worktree) = &mate.worktree
            && filter.allows_teammate(worktree.as_path())
        {
            out.push_trusted(worktree.as_path());
        }
    }
    for entry in teammate_entry_grants(task, filter) {
        out.push_trusted(entry.as_path());
    }
    // `[git] signing_key` and its `.pub` are explicitly exempt from the `~/.ssh` protection.
    if let Some(key) = &agent.signing_key {
        out.push_trusted(key.as_path());
        if let Some(text) = key.as_path().to_str() {
            out.push_trusted(&PathBuf::from(format!("{text}.pub")));
        }
    }
    for entry in AGENTS_HOME_READABLE_ENTRIES {
        out.push_trusted(&env.agents_home.as_path().join(entry));
    }
    for extra in &agent.extra_readable {
        match extra.resolve(&env.home) {
            Ok(resolved) if filter.allows_general(resolved.as_path()) => {
                out.push_trusted(resolved.as_path());
            }
            // Refused by safety filter, or unresolvable (already rejected at config load by check_sandbox_paths).
            Ok(_) | Err(_) => {}
        }
    }
    out.into_vec()
}

/// The teammate entries a full-mode run may read: the listed entries that are direct children of a teammate's task
/// directory, not private, and allowed by the safety filter. The same list is the readable entries and the teammate
/// list of the rules, so the two never differ.
fn teammate_entry_grants(task: &TaskPlaces, filter: &SafetyFilter) -> Vec<AbsolutePath> {
    let mut out = PathList::default();
    for entry in &task.teammate_entries {
        if is_teammate_entry(entry.as_path(), &task.teammate_places) && filter.allows_teammate(entry.as_path()) {
            out.push_trusted(entry.as_path());
        }
    }
    out.into_vec()
}

/// Whether `entry` is a direct child of a teammate's task directory that is not one of [`TASK_PRIVATE_DIRS`]. Anything
/// else (a private directory, a deeper path, another task's entry) is not granted, whatever the runtime listed.
fn is_teammate_entry(entry: &Path, mates: &[TeammatePlaces]) -> bool {
    let norm = normalize_lexical(entry);
    let Some(parent) = norm.parent() else {
        return false;
    };
    let Some(name) = norm.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    !TASK_PRIVATE_DIRS.contains(&name)
        && mates
            .iter()
            .any(|mate| normalize_lexical(mate.task_dir.as_path()) == parent)
}

/// Reads an absolute path from `account_env` for `name`, returning `None` when absent or not an absolute path.
fn account_env_path(account_env: &BTreeMap<EnvName, String>, name: &str) -> Option<PathBuf> {
    let value = account_env
        .iter()
        .find(|(k, _)| k.as_str() == name)
        .map(|(_, v)| v.as_str())?;
    match AbsolutePath::from_str(value) {
        Ok(parsed) => Some(parsed.as_path().to_path_buf()),
        // Non-absolute or invalid account env values fall back to the CLI's default directory.
        Err(_) => None,
    }
}

/// Deduplicated, order-preserving accumulator of normalized [`AbsolutePath`]s.
#[derive(Default)]
struct PathList {
    /// Normalized paths already recorded.
    seen: BTreeSet<PathBuf>,
    /// Output paths in insertion order.
    items: Vec<AbsolutePath>,
}

impl PathList {
    /// Normalizes `path` lexically and inserts it if valid and not yet present.
    fn push_trusted(&mut self, path: &Path) {
        let normalized = normalize_lexical(path);
        let Some(text) = normalized.to_str() else {
            return;
        };
        let Ok(abs) = AbsolutePath::from_str(text) else {
            return;
        };
        if self.seen.insert(normalized) {
            self.items.push(abs);
        }
    }

    /// Consumes the accumulator into the final path list.
    fn into_vec(self) -> Vec<AbsolutePath> {
        self.items
    }
}

/// Enforces the forbidden-path invariants (secrets, ancestors of secrets, `AGENTS_HOME`, repo checkout, git internals).
struct SafetyFilter {
    /// Secret paths that must never be overlapped (neither themselves, descendants, nor ancestors).
    secrets: Vec<PathBuf>,
    /// Shared build inputs that remain readable but must never overlap a writable grant.
    shared_build_caches: Vec<PathBuf>,
    /// Directories a CLI writes by default (see [`protected_cli_directories`]): no writable grant may overlap them.
    protected_cli: Vec<PathBuf>,
    /// Normalized `AGENTS_HOME`.
    agents_home: PathBuf,
    /// Normalized repository checkout outside its git directory, if any.
    repo_checkout: Option<PathBuf>,
    /// Normalized git common directory, if any.
    git_common_dir: Option<PathBuf>,
}

impl SafetyFilter {
    /// Builds the safety filter for `task` and `env`.
    fn new(task: &TaskPlaces, env: &RunEnvironment) -> Self {
        let home = normalize_lexical(env.home.as_path());
        let agents_home = normalize_lexical(env.agents_home.as_path());
        let mut secrets: Vec<PathBuf> = HOME_SECRET_DIRS.iter().map(|rel| home.join(rel)).collect();
        secrets.extend(ABSOLUTE_SECRET_DIRS.iter().copied().map(PathBuf::from));
        secrets.push(agents_home.join("secrets.toml"));
        secrets.push(agents_home.join("records"));
        secrets.push(agents_home.join("supervisors"));
        secrets.push(agents_home.join("supervisor-socket"));
        Self {
            secrets,
            shared_build_caches: shared_build_caches(&home),
            protected_cli: protected_cli_directories(&home),
            agents_home,
            repo_checkout: task.repo_checkout.as_ref().map(|p| normalize_lexical(p.as_path())),
            git_common_dir: task.git_common_dir.as_ref().map(|p| normalize_lexical(p.as_path())),
        }
    }

    /// Whether a user-supplied or environment-derived path (`extra_*`, `PATH`, binary dir/parent, `account_env`)
    /// is safe to grant.
    fn allows_general(&self, path: &Path) -> bool {
        let norm = normalize_lexical(path);
        if norm == Path::new("/") {
            return false;
        }
        if self.overlaps_any_secret(&norm) {
            return false;
        }
        if overlaps(&norm, &self.agents_home) {
            return false;
        }
        if let Some(checkout) = &self.repo_checkout
            && overlaps(&norm, checkout)
        {
            return false;
        }
        true
    }

    /// Whether a user-supplied or account-env path is safe to grant writable (also blocks git common dir internals).
    fn allows_writable(&self, path: &Path) -> bool {
        if !self.allows_general(path) {
            return false;
        }
        let norm = normalize_lexical(path);
        if self.shared_build_caches.iter().any(|cache| overlaps(&norm, cache)) {
            return false;
        }
        if self.protected_cli.iter().any(|dir| overlaps(&norm, dir)) {
            return false;
        }
        if let Some(git_dir) = &self.git_common_dir {
            if norm == *git_dir || git_dir.starts_with(&norm) {
                return false;
            }
            for forbidden in ["config", "hooks", "info"] {
                if overlaps(&norm, &git_dir.join(forbidden)) {
                    return false;
                }
            }
        }
        true
    }

    /// Whether a static system directory is safe to grant read-only (never encloses secrets, `AGENTS_HOME`, or checkout).
    fn allows_system_dir(&self, path: &Path) -> bool {
        let norm = normalize_lexical(path);
        if norm == Path::new("/") {
            return false;
        }
        if self.secrets.iter().any(|secret| secret.starts_with(&norm)) {
            return false;
        }
        if self.agents_home.starts_with(&norm) {
            return false;
        }
        if let Some(checkout) = &self.repo_checkout
            && checkout.starts_with(&norm)
        {
            return false;
        }
        true
    }

    /// Whether a teammate task directory or worktree is safe to grant read-only.
    fn allows_teammate(&self, path: &Path) -> bool {
        let norm = normalize_lexical(path);
        if norm == Path::new("/") || self.overlaps_any_secret(&norm) {
            return false;
        }
        if norm == self.agents_home
            || self.agents_home.starts_with(&norm)
            || norm == self.agents_home.join("worktrees")
            || norm == self.agents_home.join("tasks")
        {
            return false;
        }
        true
    }

    /// Returns `true` when `norm` equals, is inside, or is an ancestor of any secret path.
    fn overlaps_any_secret(&self, norm: &Path) -> bool {
        self.secrets.iter().any(|secret| overlaps(norm, secret))
    }
}

/// Returns the normalized shared build inputs beneath the run's home directory.
#[must_use]
pub fn shared_build_caches(home: &Path) -> Vec<PathBuf> {
    let home = normalize_lexical(home);
    SHARED_BUILD_CACHE_DIRS.iter().map(|rel| home.join(rel)).collect()
}

/// Whether a lexical grant overlaps shared build inputs, before resolving filesystem aliases.
#[must_use]
pub fn overlaps_shared_build_cache(home: &Path, path: &Path) -> bool {
    let path = normalize_lexical(path);
    shared_build_caches(home).iter().any(|cache| overlaps(&path, cache))
}

/// Returns `true` when `a` and `b` are equal or one is an ancestor of the other.
fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Resolves `.` and `..` components lexically without touching the filesystem.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

/// Whether a supervisor model run may be granted `path`: never secrets or a path overlapping `AGENTS_HOME`, except the listed readable entries and its own `supervisors/NAME`.
fn supervisor_grant_allowed(
    path: &Path,
    _home: &Path,
    agents_home: &Path,
    supervisor: &SupervisorName,
    writable: bool,
) -> bool {
    let norm = normalize_lexical(path);
    let agents_home = normalize_lexical(agents_home);
    let home = normalize_lexical(agents_home.parent().unwrap_or(&agents_home));
    let denied = norm == Path::new("/")
        || HOME_SECRET_DIRS.iter().any(|rel| overlaps(&norm, &home.join(rel)))
        || ABSOLUTE_SECRET_DIRS
            .iter()
            .any(|secret| overlaps(&norm, Path::new(*secret)))
        || (writable && overlaps(&norm, &agents_home));
    if denied || !overlaps(&norm, &agents_home) {
        return !denied;
    }
    let entries = "agents.toml,tasks,records,notifications,rules,worktrees,supervision/documents";
    entries
        .split(',')
        .map(|rel| agents_home.join(rel))
        .chain([agents_home.join("supervisors").join(supervisor.as_str())])
        .any(|entry| norm.starts_with(entry))
}

/// Full Landlock sandbox rules for one supervisor model run.
#[must_use]
pub fn supervisor_rules(
    writable: &[AbsolutePath],
    readable: &[AbsolutePath],
    connectable: &[AbsolutePath],
    home: &Path,
    agents_home: &Path,
    supervisor: &SupervisorName,
) -> SandboxRules {
    let (mut writes, mut reads, mut sockets) = (PathList::default(), PathList::default(), PathList::default());
    writable
        .iter()
        .map(AbsolutePath::as_path)
        .chain(TERMINAL_DEVICES.iter().map(Path::new))
        .filter(|path| supervisor_grant_allowed(path, home, agents_home, supervisor, true))
        .for_each(|path| writes.push_trusted(path));
    SYSTEM_DIRECTORIES
        .iter()
        .map(Path::new)
        .chain(readable.iter().map(AbsolutePath::as_path))
        .filter(|path| supervisor_grant_allowed(path, home, agents_home, supervisor, false))
        .for_each(|path| reads.push_trusted(path));
    for socket in connectable {
        sockets.push_trusted(socket.as_path());
    }
    SandboxRules {
        version: SANDBOX_RULES_VERSION,
        executable: None,
        writable_no_remove: Vec::new(),
        writable: writes.into_vec(),
        readable: Some(reads.into_vec()),
        scopes: vec![
            SandboxScope::Signals,
            SandboxScope::AbstractSockets,
            SandboxScope::UnixPaths,
        ],
        connectable: sockets.into_vec(),
        teammate_readable: Vec::new(),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod hosted_tests;
