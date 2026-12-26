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
    /// Selects the profile and reports an unsupported strict split CLI once for this run.
    #[must_use]
    pub fn for_run(
        task: &agent_core::ids::TaskId,
        level: SecurityLevel,
        cli: CliKind,
        kind: Option<&InvestigationKind>,
    ) -> Self {
        let profile = Self::select(level, cli, kind);
        if level == SecurityLevel::Strict
            && matches!(kind, Some(InvestigationKind::Split { .. }))
            && profile == Self::Standard
        {
            tracing::warn!(event = agent_core::log::LogEvent::StrictReaderSkipped.as_str(), %task, cli = cli.as_str(), reason = "unsupported_cli", "strict reader profile skipped");
        }
        profile
    }
    /// Selects a reader only for strict Codex split investigations.
    #[must_use]
    pub fn select(level: SecurityLevel, cli: CliKind, kind: Option<&InvestigationKind>) -> Self {
        match level {
            SecurityLevel::Normal => Self::Standard,
            SecurityLevel::Strict => match kind {
                Some(InvestigationKind::Split { .. }) => match cli {
                    CliKind::Codex => Self::Reader,
                    CliKind::Claude | CliKind::Gemini | CliKind::Opencode => Self::Standard,
                },
                None
                | Some(
                    InvestigationKind::Question
                    | InvestigationKind::Conflict { .. }
                    | InvestigationKind::Review
                    | InvestigationKind::Unknown(_),
                ) => Self::Standard,
            },
        }
    }
}
#[cfg(test)]
#[path = "profile/tests.rs"]
mod tests;
