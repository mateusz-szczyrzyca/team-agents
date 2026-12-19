//! Optional security review policy for approved pull requests.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::ids::AgentName;
use crate::repo_path::PathPatterns;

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
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Security {
    /// When security review is requested.
    check: SecurityCheck,
    /// Repository paths that request review in paths mode.
    paths: PathPatterns,
    /// Eligible configured investigators; empty means any free investigator.
    agents: Vec<AgentName>,
    /// Threat document path, relative to AGENTS_HOME unless absolute.
    document: PathBuf,
}

impl Security {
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

    /// Threat document path, relative to AGENTS_HOME unless absolute.
    #[must_use]
    pub fn document(&self) -> &Path {
        &self.document
    }
}

#[cfg(test)]
mod tests;
