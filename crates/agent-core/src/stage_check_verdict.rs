//! The verdict of a worker's stage-checklist report, read from its first non-empty line.

/// The verdict a worker's stage-check report states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageCheckVerdict {
    /// The checklist holds for the commit: the check passed.
    Pass,
    /// The checklist does not hold: the check failed, with the worker's one-line reason.
    Fail {
        /// The worker's one-line reason, without the `FAIL:` key.
        reason: String,
    },
    /// The first non-empty line states neither `PASS` nor `FAIL: <reason>`.
    Unclear,
}

/// The key a failure line starts with.
const FAIL_KEY: &str = "FAIL:";

/// The word of a pass line.
const PASS_WORD: &str = "PASS";

/// Reads the verdict of a worker's stage-checklist report from its first non-empty line.
///
/// The first non-empty line, trimmed, is `PASS` exactly, or starts with `FAIL:` followed by a non-empty reason.
/// Anything else — a lowercase or decorated word, a `FAIL` without a reason, an empty report — is
/// [`StageCheckVerdict::Unclear`].
#[must_use]
pub fn parse(report: &str) -> StageCheckVerdict {
    let Some(first) = report.lines().find(|line| !line.trim().is_empty()) else {
        return StageCheckVerdict::Unclear;
    };
    let line = first.trim();
    if line == PASS_WORD {
        return StageCheckVerdict::Pass;
    }
    if let Some(reason) = line.strip_prefix(FAIL_KEY) {
        let reason = reason.trim();
        if !reason.is_empty() {
            return StageCheckVerdict::Fail {
                reason: reason.to_owned(),
            };
        }
    }
    StageCheckVerdict::Unclear
}

#[cfg(test)]
mod tests;
