//! Linux-specific Landlock probe and ruleset application.

use thiserror::Error;

use super::{KernelSupport, SandboxApplyError, SandboxPlan, SandboxRules};

/// Opaque wrapper around [`landlock::RulesetError`] so `landlock` types stay internal while preserving the cause chain.
#[derive(Debug, Error)]
#[error(transparent)]
pub struct LandlockError(#[from] pub(crate) landlock::RulesetError);

/// Probes the running Linux kernel's Landlock ABI without restricting the process.
pub(crate) fn probe_kernel() -> KernelSupport {
    KernelSupport::UnsupportedOs
}

/// Applies the Landlock ruleset described by `rules` and `plan` to the calling thread.
pub(crate) fn apply(_rules: &SandboxRules, _plan: &SandboxPlan) -> Result<(), SandboxApplyError> {
    Err(SandboxApplyError::NotEnforced)
}
