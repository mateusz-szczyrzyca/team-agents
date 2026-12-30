//! Next step of a security check: whether to start one, skip it or wait.
//!
//! Pure function of the configuration, whether the item touches sensitive paths, the current tip and the check's
//! previous state.

#[cfg(test)]
pub(crate) mod tests;

use crate::config::SecurityCheck;
use crate::questions::Verdict;
use crate::state::{CommitId, SecurityCheckState, SecurityState};

/// What to do next in a security check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

/// Decides the security action for the reviewed tip and configured policy.
#[must_use]
pub fn next(
    check: SecurityCheck,
    touches_paths: bool,
    item_tip: &CommitId,
    current: Option<&SecurityCheckState>,
) -> SecurityStep {
    match check {
        SecurityCheck::Off => return SecurityStep::NotAsked,
        SecurityCheck::Paths if !touches_paths => {
            return if current.is_some_and(|check| check.tip == *item_tip && check.state == SecurityState::Skipped) {
                SecurityStep::Merge
            } else {
                SecurityStep::Skip
            };
        }
        SecurityCheck::Always | SecurityCheck::Paths => {}
    }
    let Some(current) = current.filter(|current| current.tip == *item_tip) else {
        return SecurityStep::Start;
    };
    match current.state {
        SecurityState::Running | SecurityState::AskingHuman { .. } => SecurityStep::Wait,
        SecurityState::Passed | SecurityState::Skipped | SecurityState::Allowed => SecurityStep::Merge,
        SecurityState::Blocked | SecurityState::Refused => SecurityStep::FixPass,
    }
}

/// Whether the human's answer to a security question allows the pull request: option `a`, or the word `allow`.
///
/// Anything else refuses it, including an answer of `ok` (which accepts the question's recommendation, option `b`) and no
/// answer at all.
#[must_use]
pub fn answer_allows(verdict: Option<&Verdict>) -> bool {
    let Some(Verdict::Own(answer)) = verdict else {
        return false;
    };
    let Some(word) = answer.as_str().split_whitespace().next() else {
        return false;
    };
    word.trim_end_matches(['.', ')', ',']).eq_ignore_ascii_case("a") || word.eq_ignore_ascii_case("allow")
}

/// Returns the current security check if it is still valid, or `None` if a later fix pass invalidated it.
///
/// Only blocked or refused checks saved before the item's current fix pass are stale.
/// Legacy checks without a recorded count and all other states remain current.
#[must_use]
pub fn current_check(current: Option<&SecurityCheckState>, fix_passes: usize) -> Option<&SecurityCheckState> {
    current.filter(|check| match check.state {
        SecurityState::Blocked | SecurityState::Refused => !check.fix_passes.is_some_and(|count| {
            // A recorded count beyond this platform's usize range cannot be older than the current count.
            usize::try_from(count).is_ok_and(|count| count < fix_passes)
        }),
        SecurityState::Running
        | SecurityState::Passed
        | SecurityState::Skipped
        | SecurityState::AskingHuman { .. }
        | SecurityState::Allowed => true,
    })
}
