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
}

impl Default for Verify {
    fn default() -> Self {
        Self {
            sandbox: false,
            keep_target: false,
        }
    }
}

impl Verify {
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
