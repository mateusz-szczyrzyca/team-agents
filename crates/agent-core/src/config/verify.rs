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
}

impl Default for Verify {
    fn default() -> Self {
        Self {
            sandbox: true,
            keep_target: false,
            census: Census::Off,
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
