//! Configuration of detached commit verification.

use serde::Deserialize;

/// Isolation and build cache policy for gates and checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Verify {
    /// Whether verification must run inside the kernel sandbox.
    sandbox: bool,
    /// Whether build artifacts survive subsequent verifications of a task.
    keep_target: bool,
    /// Test inventory policy for verification.
    census: Census,
    /// How many gates of different tasks the daemon runs at once.
    gates_at_once: GatesAtOnce,
}

/// Number of gates of different tasks the daemon runs at once, from 1 to 3.
/// The field is private: every value was checked by [`TryFrom`], so the daemon can use it without a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "u8")]
pub(super) struct GatesAtOnce(u8);

/// Why a `gates_at_once` value was refused.
#[derive(Debug, thiserror::Error)]
#[error("[verify] gates_at_once must be from 1 to 3, not {0}")]
pub(super) struct GatesAtOnceError(u8);

impl TryFrom<u8> for GatesAtOnce {
    type Error = GatesAtOnceError;

    /// Accepts 1, 2 and 3: more than three gates at once would leave the machine's test lock
    /// with too little headroom for the builds beside it.
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1..=3 => Ok(Self(value)),
            _ => Err(GatesAtOnceError(value)),
        }
    }
}

impl Default for Verify {
    fn default() -> Self {
        Self {
            sandbox: true,
            keep_target: false,
            census: Census::Off,
            gates_at_once: GatesAtOnce(1),
        }
    }
}

/// Test inventory comparison selected by the human.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Census {
    /// Do not list or count tests.
    #[default]
    Off,
    /// Compare nextest inventories and the captured summary.
    Nextest,
}

impl Verify {
    /// Uses fresh build artifacts even when task verifications retain theirs.
    #[must_use]
    pub const fn fresh_target(self) -> Self {
        Self {
            keep_target: false,
            ..self
        }
    }

    /// Selected test inventory policy.
    #[must_use]
    pub const fn census(self) -> Census {
        self.census
    }

    /// Number of gates of different tasks the daemon runs at once.
    #[must_use]
    pub fn gates_at_once(self) -> usize {
        usize::from(self.gates_at_once.0)
    }

    /// Whether the verification sandbox is required.
    #[must_use]
    pub const fn sandbox(self) -> bool {
        self.sandbox
    }

    /// Whether a task retains its build directory between verifications.
    #[must_use]
    pub const fn keep_target(self) -> bool {
        self.keep_target
    }
}

#[cfg(test)]
mod tests;
