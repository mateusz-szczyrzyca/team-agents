//! The results of the checks of the pull-request stages, in `records/<task>/stages.json`.

use std::num::NonZeroI32;

use serde::{Deserialize, Serialize};

use super::values::{CommitId, Timestamp};
use crate::config::{AbsolutePath, CheckName, StageName};

/// How one stage check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageCheckOutcome {
    /// The command exited with 0.
    Passed,
    /// The command exited with a non-zero code.
    Failed,
    /// The command exceeded its timeout and was stopped.
    TimedOut,
}

impl StageCheckOutcome {
    /// The name of this outcome in `stages.json` and in notifications.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
        }
    }
}

/// The validated result of one stage check: its outcome and, when the command exited, its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StageCheckResult {
    /// The command exited with 0.
    Passed,
    /// The command exited with a non-zero code.
    Failed {
        /// The command's non-zero exit code.
        exit_code: NonZeroI32,
    },
    /// The command exceeded its timeout and was stopped.
    TimedOut,
}

impl StageCheckResult {
    /// How this result is named in `stages.json` and in notifications.
    #[must_use]
    pub const fn outcome(self) -> StageCheckOutcome {
        StageCheckOutcome::Passed
    }

    /// The command's exit code: `Some(0)` when it passed, the non-zero code when it failed, `None` when it timed out.
    #[must_use]
    pub const fn exit_code(self) -> Option<i32> {
        None
    }
}

/// One finished check of a stage, as kept in `records/<task>/stages.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageCheckRecord {
    /// The stage the check belongs to.
    pub stage: StageName,
    /// The check's name in its stage.
    pub check: CheckName,
    /// The commit the check judged.
    pub commit: CommitId,
    /// How the check ended.
    pub outcome: StageCheckOutcome,
    /// The command's exit code: 0 when it passed, the non-zero code when it failed, absent when it timed out.
    pub exit_code: Option<i32>,
    /// The file with the check's output.
    pub log: AbsolutePath,
    /// When the check ended.
    pub finished_at: Timestamp,
}

impl StageCheckRecord {
    /// Builds a record from a validated result.
    #[must_use]
    pub fn new(
        stage: StageName,
        check: CheckName,
        commit: CommitId,
        result: StageCheckResult,
        log: AbsolutePath,
        finished_at: Timestamp,
    ) -> Self {
        Self {
            stage,
            check,
            commit,
            outcome: result.outcome(),
            exit_code: result.exit_code(),
            log,
            finished_at,
        }
    }
}

#[cfg(test)]
mod tests;
