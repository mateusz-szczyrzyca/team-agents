//! The results of the checks of the pull-request stages, in `records/<task>/stages.json`.

use std::num::{NonZeroI32, NonZeroU32};
use std::ops::Deref;

use serde::{Deserialize, Serialize, Serializer};

use super::values::{CommitId, PrNumber, Timestamp};
use crate::config::{AbsolutePath, CheckName, StageName};
use crate::ids::{ItemId, TaskId, TeamId};
use crate::protocol::AgentList;
use crate::repo_path::RepoPath;
use crate::review_findings::Report;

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

/// One failed `before_task_starts` check that keeps a team's tasks queued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartHoldCheck {
    /// The check's name in `before_task_starts`.
    pub name: CheckName,
    /// How the check ended: failed or timed out.
    pub outcome: StageCheckOutcome,
}

/// A team held until its failed `before_task_starts` checks pass.
///
/// Read through `StartHoldFields`: a stored hold must name a failed check and be retried after it began.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "StartHoldFields")]
pub struct StartHold {
    /// The failed checks that are tried again.
    pub checks: Vec<StartHoldCheck>,
    /// The base commit the failed checks judged.
    pub commit: CommitId,
    /// When the team was held.
    pub since: Timestamp,
    /// When the failed checks are tried again.
    pub next_try: Timestamp,
}

/// The fields of a [`StartHold`] as they are read from `state.json`, before they are checked together.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartHoldFields {
    /// The failed checks that are tried again.
    checks: Vec<StartHoldCheck>,
    /// The base commit the failed checks judged.
    commit: CommitId,
    /// When the team was held.
    since: Timestamp,
    /// When the failed checks are tried again.
    next_try: Timestamp,
}

/// Why a stored start hold holds nothing a team could wait for.
#[derive(Debug, thiserror::Error)]
pub enum InvalidStartHold {
    /// The hold names no check, so there is nothing to try again.
    #[error("start hold lists no failed check")]
    NoChecks,
    /// A check that passed is not a reason to hold the team.
    #[error("start hold lists check {name} with outcome passed, which holds nothing")]
    PassedCheck {
        /// The check that is listed as passed.
        name: CheckName,
    },
    /// The retry can only come after the hold began.
    #[error("start hold is retried before it was held")]
    NextTryBeforeSince,
}

impl TryFrom<StartHoldFields> for StartHold {
    type Error = InvalidStartHold;

    /// Refuses a hold that names no failed check, lists a passed one, or is retried before it began.
    fn try_from(fields: StartHoldFields) -> Result<Self, Self::Error> {
        if fields.checks.is_empty() {
            return Err(InvalidStartHold::NoChecks);
        }
        if let Some(check) = fields
            .checks
            .iter()
            .find(|check| check.outcome == StageCheckOutcome::Passed)
        {
            return Err(InvalidStartHold::PassedCheck {
                name: check.name.clone(),
            });
        }
        if fields.next_try < fields.since {
            return Err(InvalidStartHold::NextTryBeforeSince);
        }
        Ok(Self {
            checks: fields.checks,
            commit: fields.commit,
            since: fields.since,
            next_try: fields.next_try,
        })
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

/// One running observation check of a task, kept in `records/<task>/observations.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageObservation {
    /// The stage the check belongs to.
    pub stage: StageName,
    /// The check's name in its stage.
    pub check: CheckName,
    /// The commit the check judges.
    pub commit: CommitId,
    /// When the first try of the observation ran.
    pub started_at: Timestamp,
}

#[cfg(test)]
mod tests;

/// A question the human answers at the fix-pass limit of a failed `after_pr_published` check, kept in `stage-questions.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "StageQuestionFields")]
pub struct StageQuestion {
    /// The number of the question in the lead task's question file.
    pub number: NonZeroU32,
    /// The approved tip whose failed checks the question judges.
    pub tip: CommitId,
    /// The pull request the items are approved in.
    pub pr: PrNumber,
    /// The approved items of the pull request; one answer applies to all of them.
    pub items: Vec<ItemId>,
    /// The findings of the failed checks: a refusal starts a fix pass with them.
    pub report: Report,
    /// Whether the human has answered, and how.
    pub state: StageQuestionState,
    /// Whether the answer has been applied: a refusal has started its fix pass, so a restart does not start it again.
    pub applied: bool,
}

/// The fields of a [`StageQuestion`] as they are read from `stage-questions.json`, before their combination is checked.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StageQuestionFields {
    /// The number of the question in the lead task's question file.
    number: NonZeroU32,
    /// The approved tip whose failed checks the question judges.
    tip: CommitId,
    /// The pull request the items are approved in.
    pr: PrNumber,
    /// The approved items of the pull request; one answer applies to all of them.
    items: Vec<ItemId>,
    /// The findings of the failed checks: a refusal starts a fix pass with them.
    report: Report,
    /// Whether the human has answered, and how.
    state: StageQuestionState,
    /// Whether the answer has been applied.
    applied: bool,
}

/// A stored stage question whose fields cannot be a state of the daemon.
#[derive(Debug, thiserror::Error)]
pub enum StageQuestionError {
    /// The question still waits for its answer, so no answer can have been applied to it.
    #[error("stage question {number} is waiting for an answer but marked as applied")]
    AppliedWhileWaiting {
        /// The number of the question in the lead task's question file.
        number: NonZeroU32,
    },
}

impl TryFrom<StageQuestionFields> for StageQuestion {
    type Error = StageQuestionError;

    /// Rejects the pair "waiting, applied": the daemon marks a question applied only after its answer.
    fn try_from(fields: StageQuestionFields) -> Result<Self, Self::Error> {
        if fields.state == StageQuestionState::Waiting && fields.applied {
            return Err(StageQuestionError::AppliedWhileWaiting { number: fields.number });
        }
        Ok(Self {
            number: fields.number,
            tip: fields.tip,
            pr: fields.pr,
            items: fields.items,
            report: fields.report,
            state: fields.state,
            applied: fields.applied,
        })
    }
}

/// The state of a [`StageQuestion`]: one variant at a time, so an answer cannot be given twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageQuestionState {
    /// The human has not answered yet, and the merge waits.
    Waiting,
    /// The human allowed the change: the merge goes on under the usual guards.
    Allowed,
    /// The human refused the change: the items go back to fix the findings.
    Refused,
}

/// A question the human answers when a `before_task_closes` check with `on_fail = "ask_human"` fails, kept in
/// `acceptance-questions.json` next to `stage-questions.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptanceQuestion {
    /// The question number in the lead's file: 1 while `deferred`, the real number once the question is asked.
    pub number: NonZeroU32,
    /// The team whose acceptance failed.
    pub team: TeamId,
    /// The base branch commit whose checks failed.
    pub commit: CommitId,
    /// The names of the failed checks, in the order of the stage.
    pub checks: Vec<CheckName>,
    /// Whether the human has answered, and how.
    pub state: AcceptanceQuestionState,
    /// Whether the answer has been applied: a restart does not apply it a second time.
    pub applied: bool,
    /// The refusal of a follow-up start waiting for the lead to rest, kept in `deferred` until the file is written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    /// The human's text after `c` in a `follow_up` answer, kept until the follow-up start is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_text: Option<String>,
}

impl AcceptanceQuestion {
    /// Whether the question file was written and the human has not answered yet; a `deferred` or legacy `waiting`
    /// refusal has no open question.
    #[must_use]
    pub fn is_asked(&self) -> bool {
        self.state == AcceptanceQuestionState::Waiting && self.refusal.is_none()
    }

    /// Whether the refusal of a follow-up start still waits to be asked as a question.
    #[must_use]
    pub fn is_deferred_refusal(&self) -> bool {
        self.state == AcceptanceQuestionState::Deferred
            || (self.state == AcceptanceQuestionState::Waiting && self.refusal.is_some())
    }
}

/// The state of an [`AcceptanceQuestion`]: one variant at a time, so an answer cannot be given twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceQuestionState {
    /// The refusal waits for the lead to rest; no file is written and `number` is a placeholder.
    Deferred,
    /// The question file is written and the human has not answered yet.
    Waiting,
    /// The human answered `a`: the failed checks run again.
    RunAgain,
    /// The human answered `b`: the team is accepted as done.
    Accept,
    /// The human answered `c <text>`: a follow-up team is to be started with `follow_up_text` as its task list.
    FollowUp,
}

/// A question the human answers when an `after_pr_merged` check with `on_fail = "ask_human"` fails, kept in
/// `after-merge-questions.json` beside the task's other question files. A lead may hold several of them: a failure
/// that comes while the lead has another question open or runs waits as `deferred`, and no failure is dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AfterMergeQuestion {
    /// The question number in the lead's file: 1 while `deferred`, the real number once the question is asked.
    pub number: NonZeroU32,
    /// The team whose merged pull request failed its check.
    pub team: TeamId,
    /// The task that published the merged pull request: its stage records hold the failed checks and its rerun runs
    /// there, while the question itself is asked of the lead (`team`'s lead task, the sidecar's owner).
    pub publisher: TaskId,
    /// The merged pull request whose checks failed; its rerun is started for this pull request.
    pub pr: PrNumber,
    /// The merge commit whose checks failed.
    pub commit: CommitId,
    /// The names of the failed checks, in the order of the stage.
    pub checks: Vec<CheckName>,
    /// Where the question stands: deferred (waiting to be asked), waiting (asked, unanswered), run again (answered `a`,
    /// the rerun's records not yet arrived), dismissed (answered `b`), follow up (answered `c <text>`), or started (its
    /// follow-up team was started).
    pub state: AfterMergeQuestionState,
    /// The text the human wrote after `c)`, kept while its follow-up team is to be started; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_text: Option<String>,
    /// Why the follow-up team could not start, shown when the question asks again and kept with an asked one; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}

/// The state of an [`AfterMergeQuestion`]: one variant at a time, so an answer cannot be applied twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterMergeQuestionState {
    /// The failure waits for the lead to rest or to finish its other question; no file is written.
    Deferred,
    /// The question file is written and the human has not answered yet.
    Waiting,
    /// The human answered `a`: the failed checks run again. The entry stays until the records of that rerun arrive; a
    /// rerun the gate refuses or whose job fails is queued again at the next look of the team.
    RunAgain,
    /// The human answered `b`: nothing is run again. The entry stays for good, so that a restart does not ask the
    /// failure again.
    Dismissed,
    /// The human answered `c <text>`: a follow-up team is started with `follow_up_text` as its task list. The entry
    /// stays until the team is started, so that a restart starts the follow-up again.
    FollowUp,
    /// The follow-up team was started: the entry has no text and stays for good, so that a restart does not start the
    /// follow-up again, also after its team is removed.
    Started,
}

/// A post-merge question offering (or reporting as broken) a task list produced by a merged item, stored in
/// `produced-lists.json` beside `after-merge-questions.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducedListQuestion {
    /// The question number in the lead's file: 1 while `deferred`, the real number once asked.
    pub number: NonZeroU32,
    /// The producing team.
    pub team: TeamId,
    /// The merged item that declared `Produces:`.
    pub item: ItemId,
    /// The merged pull request.
    pub pr: PrNumber,
    /// The merge commit where the produced list was read, or `None` when the merge receipt reported none.
    #[serde(default)]
    pub commit: Option<CommitId>,
    /// Relative path of the produced task list file, or `None` when the item's `Produces:` line could not be parsed.
    #[serde(default)]
    pub path: Option<RepoPath>,
    /// Check outcome at the merge commit and lifecycle state of this question.
    pub outcome: ProducedListOutcome,
    /// Progress of starting the approved produced list as a new team; omitted when idle for backward compatibility.
    #[serde(default, skip_serializing_if = "ProducedListStart::is_idle")]
    pub start: ProducedListStart,
    /// Refusal reason from a previous failed start attempt, persisted until the re-asked question is answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}

/// Progress of starting a new team for an approved [`ProducedListQuestion`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProducedListStart {
    /// No team has been reserved or started yet.
    #[default]
    Idle,
    /// `team` was reserved in `produced-lists.json` right before `state.json` was saved.
    Reserved {
        /// The team ID reserved for this approved start.
        team: TeamId,
    },
    /// `team` was created and durably settled.
    Started {
        /// The team ID started from this approved produced list.
        team: TeamId,
    },
}

impl ProducedListStart {
    /// Whether no team has been reserved or started yet.
    #[must_use]
    pub const fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }
}

/// Whether the produced task list passed or failed its check at the merge commit, and where its question stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProducedListOutcome {
    /// The list passed its check at the merge commit and can be started as a new team.
    Valid {
        /// Validated task list text read at the merge commit.
        text: String,
        /// Recommended agents (producing team's roster, coordinator first).
        recommended: AgentList,
        /// Lifecycle state of this valid question.
        state: ProducedListQuestionState,
    },
    /// The list failed its check at the merge commit; only `b` (dismiss) is offered.
    Broken {
        /// Why the check at the merge commit failed.
        error: String,
        /// Lifecycle state of this broken question (`deferred`, `waiting`, or `dismissed`).
        state: BrokenProducedListState,
    },
}

/// The lifecycle state of a valid [`ProducedListQuestion`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProducedListQuestionState {
    /// Waiting for the lead to rest or finish another question.
    Deferred,
    /// Question file is written and waiting for the human's answer.
    Waiting,
    /// Answered `a` or `run: <agents...>`: chosen agents are recorded for starting the new team.
    Start {
        /// Agents chosen to start the new team.
        agents: AgentList,
    },
    /// Answered `b`: do not start the list; stays so a restart does not ask again.
    Dismissed,
}

/// The lifecycle state of a broken [`ProducedListQuestion`]: a broken list can never transition to `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokenProducedListState {
    /// Waiting for the lead to rest or finish another question.
    Deferred,
    /// Question file is written and waiting for the human's `b` answer.
    Waiting,
    /// Answered `b`: stays so a restart does not ask again.
    Dismissed,
}

#[cfg(test)]
mod produced_list_tests {
    use std::num::NonZeroU32;

    use crate::ids::AgentName;
    use crate::protocol::AgentList;
    use crate::state::PrNumber;

    use super::{
        BrokenProducedListState, ProducedListOutcome, ProducedListQuestion, ProducedListQuestionState,
        ProducedListStart,
    };

    fn agent_list(names: &[&str]) -> AgentList {
        let parsed: Vec<AgentName> = names.iter().map(|name| name.parse().expect("valid agent")).collect();
        AgentList::try_from(parsed).expect("valid agent list")
    }

    #[test]
    fn produced_list_question_rejects_contradictory_and_invalid_json_records() {
        let cases = [
            // Start without text, error, or chosen agents (flat legacy shape).
            r#"{
                "number": 1,
                "team": "team-20261111-193001-a1b2",
                "item": "1.1",
                "pr": 7,
                "commit": "cccccccccccccccccccccccccccccccccccccccc",
                "path": "tasks/next.md",
                "state": "start"
            }"#,
            // Waiting record containing both text and error.
            r##"{
                "number": 1,
                "team": "team-20261111-193001-a1b2",
                "item": "1.1",
                "pr": 7,
                "commit": "cccccccccccccccccccccccccccccccccccccccc",
                "path": "tasks/next.md",
                "outcome": {
                    "outcome": "valid",
                    "text": "# Next",
                    "error": "broken",
                    "recommended": ["claude-1"],
                    "state": { "state": "waiting" }
                }
            }"##,
            // Valid start without agents.
            r##"{
                "number": 1,
                "team": "team-20261111-193001-a1b2",
                "item": "1.1",
                "pr": 7,
                "commit": "cccccccccccccccccccccccccccccccccccccccc",
                "path": "tasks/next.md",
                "outcome": {
                    "outcome": "valid",
                    "text": "# Next",
                    "recommended": ["claude-1"],
                    "state": { "state": "start" }
                }
            }"##,
            // Valid start with empty agents.
            r##"{
                "number": 1,
                "team": "team-20261111-193001-a1b2",
                "item": "1.1",
                "pr": 7,
                "commit": "cccccccccccccccccccccccccccccccccccccccc",
                "path": "tasks/next.md",
                "outcome": {
                    "outcome": "valid",
                    "text": "# Next",
                    "recommended": ["claude-1"],
                    "state": { "state": "start", "agents": [] }
                }
            }"##,
            // Valid start with duplicate agents.
            r##"{
                "number": 1,
                "team": "team-20261111-193001-a1b2",
                "item": "1.1",
                "pr": 7,
                "commit": "cccccccccccccccccccccccccccccccccccccccc",
                "path": "tasks/next.md",
                "outcome": {
                    "outcome": "valid",
                    "text": "# Next",
                    "recommended": ["claude-1"],
                    "state": { "state": "start", "agents": ["claude-1", "claude-1"] }
                }
            }"##,
            // Broken outcome attempting start state.
            r#"{
                "number": 1,
                "team": "team-20261111-193001-a1b2",
                "item": "1.1",
                "pr": 7,
                "commit": "cccccccccccccccccccccccccccccccccccccccc",
                "path": "tasks/next.md",
                "outcome": {
                    "outcome": "broken",
                    "error": "missing file",
                    "state": "start"
                }
            }"#,
            // Invalid RepoPath traversal.
            r#"{
                "number": 1,
                "team": "team-20261111-193001-a1b2",
                "item": "1.1",
                "pr": 7,
                "commit": "cccccccccccccccccccccccccccccccccccccccc",
                "path": "../escape.md",
                "outcome": {
                    "outcome": "broken",
                    "error": "missing file",
                    "state": "waiting"
                }
            }"#,
        ];

        for (index, raw) in cases.iter().enumerate() {
            let error = serde_json::from_str::<ProducedListQuestion>(raw)
                .expect_err(&format!("case {index} must be rejected: {raw}"));
            assert_ne!(error.to_string(), "");
        }
    }

    #[test]
    fn produced_list_question_roundtrips_valid_and_broken_variants() {
        let valid_start = ProducedListQuestion {
            number: NonZeroU32::MIN,
            team: "team-20261111-193001-a1b2".parse().unwrap(),
            item: "1.1".parse().unwrap(),
            pr: PrNumber::new(NonZeroU32::new(7).unwrap()),
            commit: Some("cccccccccccccccccccccccccccccccccccccccc".parse().unwrap()),
            path: Some("tasks/next.md".parse().unwrap()),
            outcome: ProducedListOutcome::Valid {
                text: "# Next\n".to_owned(),
                recommended: agent_list(&["claude-1"]),
                state: ProducedListQuestionState::Start {
                    agents: agent_list(&["codex-1", "claude-1"]),
                },
            },
            start: ProducedListStart::Idle,
            refusal: None,
        };
        let broken_waiting = ProducedListQuestion {
            outcome: ProducedListOutcome::Broken {
                error: "missing file".to_owned(),
                state: BrokenProducedListState::Waiting,
            },
            ..valid_start.clone()
        };

        for question in [valid_start, broken_waiting] {
            let json = serde_json::to_string(&question).unwrap();
            let decoded: ProducedListQuestion = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, question);
        }
    }

    #[test]
    fn produced_list_question_roundtrips_absent_commit_and_path() {
        let broken_missing = ProducedListQuestion {
            number: NonZeroU32::MIN,
            team: "team-20261111-193001-a1b2".parse().unwrap(),
            item: "1.1".parse().unwrap(),
            pr: PrNumber::new(NonZeroU32::new(7).unwrap()),
            commit: None,
            path: None,
            outcome: ProducedListOutcome::Broken {
                error: "invalid Produces: line".to_owned(),
                state: BrokenProducedListState::Waiting,
            },
            start: ProducedListStart::Idle,
            refusal: None,
        };
        let json = serde_json::to_string(&broken_missing).unwrap();
        let decoded: ProducedListQuestion = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, broken_missing);

        let omitted = r#"{
            "number": 1,
            "team": "team-20261111-193001-a1b2",
            "item": "1.1",
            "pr": 7,
            "outcome": {
                "outcome": "broken",
                "error": "invalid Produces: line",
                "state": "waiting"
            }
        }"#;
        let decoded_omitted: ProducedListQuestion = serde_json::from_str(omitted).unwrap();
        assert_eq!(decoded_omitted, broken_missing);

        let legacy = r#"{
            "number": 1,
            "team": "team-20261111-193001-a1b2",
            "item": "1.1",
            "pr": 7,
            "commit": "cccccccccccccccccccccccccccccccccccccccc",
            "path": "tasks/next.md",
            "outcome": {
                "outcome": "broken",
                "error": "missing file",
                "state": "waiting"
            }
        }"#;
        let decoded_legacy: ProducedListQuestion = serde_json::from_str(legacy).unwrap();
        assert_eq!(
            decoded_legacy.commit,
            Some("cccccccccccccccccccccccccccccccccccccccc".parse().unwrap())
        );
        assert_eq!(decoded_legacy.path, Some("tasks/next.md".parse().unwrap()));
    }
}
