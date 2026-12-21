//! The results of the checks of the pull-request stages, in `records/<task>/stages.json`.

use std::num::{NonZeroI32, NonZeroU32};
use std::ops::Deref;

use serde::{Deserialize, Serialize, Serializer};

use super::values::{CommitId, Timestamp};
use crate::config::{AbsolutePath, CheckName, StageName};
use crate::ids::ItemId;
use crate::review_findings::Report;
use crate::state::PullRequest;

/// The stage question waiting for the human's answer, kept in `records/<task>/stage-question.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageQuestion {
    /// The question number in the lead task's questions file.
    pub question: NonZeroU32,
    /// The approved tip whose checks failed.
    pub tip: CommitId,
    /// The approved pull request held by the question.
    pub pr: PullRequest,
    /// The approved items of the pull request held by the question.
    pub items: Vec<ItemId>,
    /// The findings a refusal sends back to fix.
    pub report: Report,
    /// Whether the question waits, was allowed or was refused.
    pub state: StageQuestionState,
}

/// What the human answered to a stage question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageQuestionState {
    /// The question waits for the human.
    AskingHuman,
    /// The human allowed the merge.
    Allowed,
    /// The human refused the merge.
    Refused,
}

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
        match self {
            Self::Passed => StageCheckOutcome::Passed,
            Self::Failed { .. } => StageCheckOutcome::Failed,
            Self::TimedOut => StageCheckOutcome::TimedOut,
        }
    }

    /// The command's exit code: `Some(0)` when it passed, the non-zero code when it failed, `None` when it timed out.
    #[must_use]
    pub const fn exit_code(self) -> Option<i32> {
        match self {
            Self::Passed => Some(0),
            Self::Failed { exit_code } => Some(exit_code.get()),
            Self::TimedOut => None,
        }
    }
}

/// The readable fields of a [`StageCheckRecord`], reached through [`Deref`] without a way to change them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StageCheckRecordView {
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

/// One finished check of a stage, as kept in `records/<task>/stages.json`.
///
/// The result is validated through [`StageCheckResult`] when the record is built or read, so `outcome` and
/// `exit_code` can never contradict each other.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawStageCheckRecord")]
pub struct StageCheckRecord {
    /// The validated fields, read through [`Deref`].
    view: StageCheckRecordView,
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
            view: StageCheckRecordView {
                stage,
                check,
                commit,
                outcome: result.outcome(),
                exit_code: result.exit_code(),
                log,
                finished_at,
            },
        }
    }
}

impl Deref for StageCheckRecord {
    type Target = StageCheckRecordView;

    fn deref(&self) -> &Self::Target {
        &self.view
    }
}

impl Serialize for StageCheckRecord {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.view.serialize(serializer)
    }
}

/// The wire form of [`StageCheckRecord`] before its `(outcome, exit_code)` pair is validated.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStageCheckRecord {
    /// The stage the check belongs to.
    stage: StageName,
    /// The check's name in its stage.
    check: CheckName,
    /// The commit the check judged.
    commit: CommitId,
    /// How the check ended.
    outcome: StageCheckOutcome,
    /// The command's exit code as written in the file.
    exit_code: Option<i32>,
    /// The file with the check's output.
    log: AbsolutePath,
    /// When the check ended.
    finished_at: Timestamp,
}

/// Why a raw record's `(outcome, exit_code)` pair is not a valid stage check result.
#[derive(Debug, thiserror::Error)]
#[error("outcome {outcome:?} cannot have exit code {exit_code:?}")]
struct InvalidStageCheckResult {
    /// The refused outcome.
    outcome: StageCheckOutcome,
    /// The refused exit code.
    exit_code: Option<i32>,
}

impl TryFrom<RawStageCheckRecord> for StageCheckRecord {
    type Error = InvalidStageCheckResult;

    fn try_from(raw: RawStageCheckRecord) -> Result<Self, Self::Error> {
        let RawStageCheckRecord {
            stage,
            check,
            commit,
            outcome,
            exit_code,
            log,
            finished_at,
        } = raw;
        let result = match (outcome, exit_code) {
            (StageCheckOutcome::Passed, Some(0)) => StageCheckResult::Passed,
            (StageCheckOutcome::Failed, Some(code)) => match NonZeroI32::new(code) {
                Some(exit_code) => StageCheckResult::Failed { exit_code },
                None => return Err(InvalidStageCheckResult { outcome, exit_code }),
            },
            (StageCheckOutcome::TimedOut, None) => StageCheckResult::TimedOut,
            (outcome, exit_code) => return Err(InvalidStageCheckResult { outcome, exit_code }),
        };
        Ok(Self::new(stage, check, commit, result, log, finished_at))
    }
}

#[cfg(test)]
mod tests;
