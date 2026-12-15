//! Whether the first prompt of a run tells it what the sandbox changes.
//!
//! A run whose agent's sandbox mode is not `off` is sandboxed: its first prompt says which refs the harness fetched
//! before the run and that `git fetch` fails in the sandbox. A run in mode `off` gets the prompt it always got.

/// Whether a run is sandboxed, that is its agent's sandbox mode is not `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxedRun {
    /// The run's sandbox mode is not `off`: its first prompt describes the sandbox.
    Sandboxed,
    /// The run's sandbox mode is `off`: its first prompt says nothing about the sandbox.
    Unsandboxed,
}

impl SandboxedRun {
    /// `Sandboxed` when `sandboxed` holds, `Unsandboxed` otherwise. The flag is the decision of the daemon, which
    /// knows the mode of the agent; this is the one place where that decision enters the prompt composer.
    #[must_use]
    pub fn from_flag(sandboxed: bool) -> Self {
        if sandboxed { Self::Sandboxed } else { Self::Unsandboxed }
    }
}
