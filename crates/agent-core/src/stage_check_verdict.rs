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

/// Reads the verdict of a worker's stage-checklist report from its first non-empty line.
#[must_use]
pub fn parse(_report: &str) -> StageCheckVerdict {
    StageCheckVerdict::Fail {
        reason: String::new(),
    }
}

#[cfg(test)]
mod tests;
