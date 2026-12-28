//! Machine-wide confinement level and reader programs, plus approved-pull-request security review policy.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{AgentConfig, ConfigError, InvestigatorConfig, Program, Sandbox, SandboxMode};
use crate::ids::{AgentName, InvestigatorName};
use crate::repo_path::PathPatterns;

/// How strongly the harness confines agent runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityLevel {
    /// Keep the existing run policies.
    #[default]
    Normal,
    /// Enable the security level's policies.
    Strict,
}

/// Which approved pull requests request a security check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityCheck {
    /// Do not request security checks.
    #[default]
    Off,
    /// Check every approved pull request.
    Always,
    /// Check pull requests touching configured paths.
    Paths,
}

/// The optional `[security]` policy.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Security {
    /// Machine-wide confinement level; omitted keys keep existing behaviour.
    level: SecurityLevel,
    /// Programs coordinators and investigators may execute under strict policies.
    reader_programs: Vec<Program>,
    /// When security review is requested.
    check: SecurityCheck,
    /// Repository paths that request review in paths mode.
    paths: PathPatterns,
    /// Eligible configured investigators; empty means any free investigator.
    agents: Vec<AgentName>,
    /// Threat document path, relative to `AGENTS_HOME` unless absolute.
    document: PathBuf,
}

/// Default security-sensitive prefixes, including both module files and their submodules.
const DEFAULT_PATHS: &[&str] = &[
    "crates/agent-core/src/sandbox*",
    "crates/agent-core/src/sandbox*/",
    "crates/agent-runtime/src/sandbox*",
    "crates/agent-runtime/src/sandbox*/",
    "crates/agent-runtime/src/run/launch*",
    "crates/agent-runtime/src/run/launch*/",
    "crates/agent/src/commands/sandbox_exec.rs",
    "crates/agent-runtime/src/contained_file.rs",
    "config/quadlet/",
    "config/systemd/",
    "Containerfile",
    "crates/agent-core/src/cgroup*",
    "crates/agent-core/src/cgroup*/",
    "crates/agent-runtime/src/cgroup*",
    "crates/agent-runtime/src/cgroup*/",
    "crates/agent-core/src/decide/control.rs",
    "crates/agent/src/daemon/access.rs",
    "crates/agent/src/daemon/control*",
    "crates/agent/src/daemon/control*/",
    "crates/agent-runtime/src/control_tokens*",
    "crates/agent-runtime/src/control_tokens*/",
    "crates/agent-runtime/src/cli_socket*",
    "crates/agent-runtime/src/cli_socket*/",
    "crates/agent-runtime/src/github*",
    "crates/agent-runtime/src/github*/",
    "crates/agent/src/daemon/merge*",
    "crates/agent/src/daemon/merge*/",
    "crates/agent/src/daemon/pr*",
    "crates/agent/src/daemon/pr*/",
    "crates/agent/src/daemon/review*",
    "crates/agent/src/daemon/review*/",
    "crates/agent-runtime/src/settings*",
    "crates/agent-runtime/src/settings*/",
    "crates/agent-runtime/src/debug_redaction*",
    "crates/agent-runtime/src/debug_redaction*/",
    "crates/agent-runtime/src/git*",
    "crates/agent-runtime/src/git*/",
    "crates/agent-runtime/src/commit_guard*",
    "crates/agent-runtime/src/commit_guard*/",
    "crates/agent-core/src/decide/checks*",
    "crates/agent-core/src/decide/checks*/",
    "crates/agent-core/src/decide/commit_guard*",
    "crates/agent-core/src/decide/commit_guard*/",
    "crates/agent-core/src/config/security*",
    "crates/agent-core/src/config/security*/",
    "tools/",
    "Makefile",
    ".github/",
    "AGENTS.md",
    "CLAUDE.md",
    "crates/agent/src/daemon/bus_host*",
    "crates/agent/src/daemon/bus_host*/",
    "crates/agent/src/daemon/bus_security.rs",
    "agentbus/",
    "prompts/",
    "build.rs",
    ".cargo/",
    "rust-toolchain.toml",
    "Cargo.toml",
    "Cargo.lock",
];

impl Default for Security {
    fn default() -> Self {
        Self {
            level: SecurityLevel::Normal,
            reader_programs: [
                "sh", "cat", "head", "tail", "grep", "rg", "ls", "wc", "cut", "sort", "uniq", "nl", "tr", "diff",
                "find", "sed", "od", "date", "git",
            ]
            .into_iter()
            .map(Program::literal)
            .collect(),
            check: SecurityCheck::Off,
            paths: default_paths(),
            agents: Vec::new(),
            document: PathBuf::from("security/security-threats.md"),
        }
    }
}

/// Parses the fixed, bounded list; the defaults test checks every literal and matching semantics.
///
/// # Panics
/// Panics only if the source literals cease to be valid patterns or exceed the pattern count bound.
#[expect(
    clippy::expect_used,
    reason = "fixed default patterns and their count are covered by the defaults test"
)]
fn default_paths() -> PathPatterns {
    let patterns = DEFAULT_PATHS
        .iter()
        .map(|pattern| pattern.parse())
        .collect::<Result<Vec<_>, _>>()
        .expect("default security patterns are valid literals");
    PathPatterns::try_from(patterns).expect("default security patterns fit the pattern limit")
}

impl Security {
    /// Refuses strict configurations containing a run identity without a full sandbox.
    ///
    /// # Errors
    /// Returns [`ConfigError::StrictRequiresFullSandbox`] naming the first weaker agent.
    pub(super) fn check_level(
        &self,
        agents: &BTreeMap<AgentName, AgentConfig>,
        investigators: &BTreeMap<InvestigatorName, InvestigatorConfig>,
        sandbox: &Sandbox,
    ) -> Result<(), ConfigError> {
        if self.level == SecurityLevel::Normal {
            return Ok(());
        }
        let modes = agents.iter().map(|(name, agent)| (name.clone(), agent.sandbox)).chain(
            investigators
                .iter()
                .map(|(name, agent)| (AgentName::from(name), agent.sandbox)),
        );
        for (name, override_mode) in modes {
            let mode = override_mode.unwrap_or(sandbox.mode());
            if mode != SandboxMode::Full {
                return Err(ConfigError::StrictRequiresFullSandbox { name, mode });
            }
        }
        Ok(())
    }

    /// The machine-wide confinement level.
    #[must_use]
    pub const fn level(&self) -> SecurityLevel {
        self.level
    }

    /// Programs coordinators and investigators may execute under strict policies.
    #[must_use]
    pub fn reader_programs(&self) -> &[Program] {
        &self.reader_programs
    }

    /// Checks the threat document and checker names at the configuration boundary.
    ///
    /// # Errors
    /// Returns [`ConfigError::SecurityDocumentEmpty`] for an empty threat document path,
    /// [`ConfigError::SecurityAgentUnknown`] for an unconfigured name,
    /// [`ConfigError::SecurityAgentTwice`] for a duplicate, or
    /// [`ConfigError::SecurityAgentNotInvestigator`] for a normal agent or worker, then the errors of
    /// [`Security::check_security_only`] against the `[replacement] agents` of `replacement`.
    pub(super) fn check_agents(
        &self,
        configured: &BTreeMap<AgentName, AgentConfig>,
        investigators: &BTreeMap<InvestigatorName, InvestigatorConfig>,
        replacement: &[AgentName],
    ) -> Result<(), ConfigError> {
        if self.document.as_os_str().is_empty() {
            return Err(ConfigError::SecurityDocumentEmpty);
        }
        let names: HashSet<_> = investigators.keys().map(InvestigatorName::as_str).collect();
        let mut seen = HashSet::new();
        for name in &self.agents {
            let investigator = names.contains(name.as_str());
            if !investigator && !configured.contains_key(name) {
                return Err(ConfigError::SecurityAgentUnknown { name: name.clone() });
            }
            if !seen.insert(name) {
                return Err(ConfigError::SecurityAgentTwice { name: name.clone() });
            }
            if !investigator {
                return Err(ConfigError::SecurityAgentNotInvestigator { name: name.clone() });
            }
        }
        self.check_security_only(investigators, replacement)
    }

    /// Checks that every `security_only` investigator can be used, and only as a security checker. A new key, so no
    /// file written before it is refused.
    ///
    /// # Errors
    /// [`ConfigError::ReplacementSecurityOnly`] for one named in `[replacement] agents`, or
    /// [`ConfigError::SecurityOnlyUnused`] for one a non-empty `[security] agents` does not name.
    fn check_security_only(
        &self,
        investigators: &BTreeMap<InvestigatorName, InvestigatorConfig>,
        replacement: &[AgentName],
    ) -> Result<(), ConfigError> {
        let named =
            |list: &[AgentName], name: &InvestigatorName| list.iter().any(|agent| agent.as_str() == name.as_str());
        for name in investigators
            .iter()
            .filter(|(_, investigator)| investigator.security_only)
            .map(|(name, _)| name)
        {
            if named(replacement, name) {
                return Err(ConfigError::ReplacementSecurityOnly { name: name.into() });
            }
            if !self.agents.is_empty() && !named(&self.agents, name) {
                return Err(ConfigError::SecurityOnlyUnused { name: name.clone() });
            }
        }
        Ok(())
    }

    /// When security review is requested.
    #[must_use]
    pub const fn check(&self) -> SecurityCheck {
        self.check
    }

    /// Repository path patterns checked in paths mode.
    #[must_use]
    pub const fn paths(&self) -> &PathPatterns {
        &self.paths
    }

    /// Eligible investigators; empty means any free investigator.
    #[must_use]
    pub fn agents(&self) -> &[AgentName] {
        &self.agents
    }

    /// Threat document path, relative to `AGENTS_HOME` unless absolute.
    #[must_use]
    pub fn document(&self) -> &Path {
        &self.document
    }
}

#[cfg(test)]
mod tests;
