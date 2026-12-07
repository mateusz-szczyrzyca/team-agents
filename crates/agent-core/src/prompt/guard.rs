//! Texts explaining commit refusals for outstanding worker steps.

use super::{Audience, PromptSpec};

/// The commit guard's worker-step texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardPrompt {
    /// A staged file belongs to an outstanding worker request.
    WorkerStepOut,
}

impl GuardPrompt {
    /// Every entry in the guard catalog.
    pub const ALL: &'static [Self] = &[Self::WorkerStepOut];

    /// The file and variables of this text.
    #[must_use]
    pub const fn spec(self) -> PromptSpec {
        match self {
            Self::WorkerStepOut => PromptSpec::new(
                "harness/guard/worker-step-out.md",
                Audience::Model,
                &["step", "request", "path"],
            ),
        }
    }
}
