//! Prompt catalog for the supervisor model runs.

use super::{Audience, PromptSpec};

/// Prompts read by a supervisor's model run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorPrompt {
    /// Initial wake prompt explaining the supervisor's role and this run's events.
    Wake,
}

impl SupervisorPrompt {
    /// Every entry in the supervisor prompt catalog.
    pub const ALL: &'static [Self] = &[Self::Wake];

    /// The file and variables of this prompt.
    #[must_use]
    pub const fn spec(self) -> PromptSpec {
        match self {
            Self::Wake => PromptSpec::new("supervisor/wake.md", Audience::Model, &["supervisor", "events"]),
        }
    }
}
