//! Pure computation of Landlock sandbox places (`sandbox-rules.json`) for one agent run.
//!
//! Nothing here touches the filesystem or kernel: the caller passes the task's paths, the agent's configuration, and
//! the run's environment, and receives the portable rules specification consumed by `agent sandbox-exec`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::{AbsolutePath, EnvName, SandboxMode, SandboxPath};
use crate::kinds::CliKind;

/// Schema version written into `sandbox-rules.json` (shared contract with `agent-runtime::sandbox`).
pub const SANDBOX_RULES_VERSION: u32 = 1;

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
    /// (`LANDLOCK_ACCESS_FS_RESOLVE_UNIX`, requested in `full` mode only).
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
    /// Schema version (always [`SANDBOX_RULES_VERSION`]).
    version: u32,
    /// Deduplicated absolute paths writable (and readable) with everything beneath them.
    writable: Vec<AbsolutePath>,
    /// `None` (`null` in JSON) leaves reading unrestricted (`writes` mode); `Some` restricts reading and executing to
    /// these paths plus `writable` (`full` mode).
    readable: Option<Vec<AbsolutePath>>,
    /// Requested optional kernel scopes.
    scopes: Vec<SandboxScope>,
}

impl SandboxRules {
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
    /// The repository's git common directory (e.g. `<repo>/.git`), if the task has a worktree. Only its `objects/`,
    /// `refs/`, and `logs/` subdirectories become writable; the common directory itself is read-only in `full` mode.
    pub git_common_dir: Option<AbsolutePath>,
    /// The worktree's own git admin directory (e.g. `<repo>/.git/worktrees/<name>`), if the task has a worktree.
    pub git_worktree_dir: Option<AbsolutePath>,
    /// The repository's main checkout outside its git directory, if any; never granted readable or writable.
    pub repo_checkout: Option<AbsolutePath>,
    /// The shared bus directory (`AGENTS_HOME/bus/`).
    pub bus_dir: AbsolutePath,
    /// Other task directories and worktrees of the same team, granted read-only in `full` mode. For a pool worker
    /// from outside the team, the caller passes the requester's worktree and task directory here.
    pub teammate_places: Vec<TeammatePlaces>,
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
    /// The temporary directory (e.g. `/tmp`).
    pub temp_dir: AbsolutePath,
    /// Every directory in the run's `PATH`.
    pub path_dirs: Vec<AbsolutePath>,
    /// Resolved paths (symlinks followed) of configured binaries from `[binaries]`.
    pub resolved_binaries: Vec<AbsolutePath>,
}

/// Computes the portable `sandbox-rules.json` specification for one run, or `None` when `agent.mode` is
/// [`SandboxMode::Off`].
#[must_use]
pub fn sandbox_rules(_task: &TaskPlaces, _agent: &AgentSandboxConfig, _env: &RunEnvironment) -> Option<SandboxRules> {
    Some(SandboxRules {
        version: 0,
        writable: Vec::new(),
        readable: None,
        scopes: Vec::new(),
    })
}

#[cfg(test)]
mod tests;
