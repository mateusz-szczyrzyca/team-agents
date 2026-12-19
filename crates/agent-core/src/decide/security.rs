//! Next step of a security check: whether to start one, skip it or wait.
//!
//! Pure function of the configuration, whether the item touches sensitive paths, the current tip and the check's
//! previous state.

#[cfg(test)]
pub(crate) mod tests;

use crate::config::SecurityCheck;
use crate::state::{CommitId, SecurityCheckState, SecurityState};

/// What to do next in a security check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::exhaustive_enums)]
pub enum SecurityStep {
    /// The check was never asked for.
    NotAsked,
    /// The check is skipped.
    Skip,
    /// The check is started.
    Start,
    /// The check continues running.
    Wait,
    /// The item is merged without waiting for the check.
    Merge,
    /// The item enters the fix-pass phase without waiting for the check.
    FixPass,
    /// The check asks a human.
    AskHuman,
}

/// Decides what to do next in a security check.
///
/// # Panics
/// Panics only on bugs: the arguments are checked at the boundary.
#[expect(
    clippy::needless_pass_by_value,
    reason = "stub function, unused arguments will be used in real implementation"
)]
#[must_use]
pub fn next(
    check: SecurityCheck,
    touches_paths: bool,
    item_tip: &CommitId,
    current: Option<&SecurityCheckState>,
) -> SecurityStep {
    let _ = (check, touches_paths, item_tip, current);
    SecurityStep::AskHuman
}
