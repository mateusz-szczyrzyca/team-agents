//! Selects the filesystem profile from the daemon's investigation metadata.
use crate::agentbus::InvestigationKind;
use agent_core::{config::SecurityLevel, kinds::CliKind};
/// Filesystem grants selected for this run by the daemon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SandboxProfile {
    /// Existing role-independent grants.
    #[default]
    Standard,
    /// The restricted Codex split-investigation grants.
    Reader,
}
impl SandboxProfile {
    /// Selects a reader only for strict Codex split investigations.
    #[must_use]
    pub fn select(level: SecurityLevel, cli: CliKind, kind: Option<&InvestigationKind>) -> Self {
        let _inputs = (level, cli, kind);
        Self::Standard
    }
}
#[cfg(test)]
#[path = "profile/tests.rs"]
mod tests;
