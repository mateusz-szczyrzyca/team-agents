//! What happens in a round beyond what its runs do: gates, checks, the pull request and its reviews, questions,
//! controls, notifications, and the ends of a round and a team.
//!
//! An [`EventRecord`] is one such happening with its time, team and rounds. Its payload, a [`HistoryEvent`], is kept as
//! JSON in the ledger of the history (`docs/history.md`, "Events"), so a variant is a format that old data must read.

use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use strum::{Display, EnumString, IntoStaticStr, VariantArray, VariantNames};

use crate::decide::control::DecidedBy;
use crate::decide::round::AskReason;
use crate::ids::{AgentName, BranchName, InvestigatorName, ItemId, RoundId, RunId, TaskId, TeamId};
use crate::kinds::{CliKind, Keyword, Tier, UnknownKeyword};
use crate::protocol::{Client, ControlAction, Target};
use crate::state::{AnsweredVia, CommitId, GateRecord, PhaseKind, PrNumber, RoundEnd, Timestamp};

use super::{CheckpointCause, CheckpointContent, CheckpointJob};
use crate::status::ReviewVerdict;

/// Which record a write was about, for the message of an error; for the records of a run and a team also the `kind` the
/// ledger keeps them under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumString, IntoStaticStr, VariantNames)]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<RecordKind>)]
pub enum RecordKind {
    /// A team starting.
    Team,
    /// A round opening.
    Round,
    /// A run starting.
    Run,
    /// The process of a run starting.
    Launch,
    /// A session observed in a running CLI.
    Session,
    /// A step of a run.
    Step,
    /// A run ending.
    RunEnd,
    /// Why the harness stopped a run.
    RunStopCause,
    /// What a run changed.
    Changes,
    /// A snapshot of a task's worktree.
    Snapshot,
    /// An event of a round: a gate, a pull request, a question and the like.
    Event,
    /// A read of a task's plan, kept in `plan_versions`.
    Plan,
    /// A judgement of a task's plan step, kept in `step_judgements`.
    Judgement,
}

impl Keyword for RecordKind {
    const WHAT: &'static str = "kind of record";
}

/// Which record is missing in [`HistoryEvent::Lost`], as the ledger names kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "&'static str")]
pub enum LostKind {
    /// A record with tables of its own (`team`, `round`, `run`, `launch`, `session`, `step`, `run_end`, `changes`).
    Record(RecordKind),
    /// An event (`gate`, `checked`, `pull_opened`, ...).
    Event(EventKind),
}

impl LostKind {
    /// The keyword as a static string slice.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Record(kind) => kind.into(),
            Self::Event(kind) => kind.into(),
        }
    }
}

impl fmt::Display for LostKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<LostKind> for &'static str {
    fn from(kind: LostKind) -> Self {
        kind.as_str()
    }
}

impl FromStr for LostKind {
    type Err = UnknownKeyword;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match RecordKind::from_str(text) {
            Ok(RecordKind::Event | RecordKind::Plan | RecordKind::Judgement) => {
                return Err(UnknownKeyword::of::<RecordKind>(text));
            }
            Ok(kind) => return Ok(Self::Record(kind)),
            Err(_) => {}
        }
        match EventKind::from_str(text)? {
            kind @ (EventKind::SplitDecision
            | EventKind::Gate
            | EventKind::Checked
            | EventKind::PullOpened
            | EventKind::PullPushed
            | EventKind::PullReady
            | EventKind::ReviewAsked
            | EventKind::ReviewSubmitted
            | EventKind::FindingExplained
            | EventKind::FindingAccepted
            | EventKind::FindingRejected
            | EventKind::FindingRaised
            | EventKind::SecondOpinionEnded
            | EventKind::SecondOpinionAsked
            | EventKind::FindingConfirmed
            | EventKind::FindingNotConfirmed
            | EventKind::FixPassStarted
            | EventKind::PullApproved
            | EventKind::PullMerged
            | EventKind::PullHandedOver
            | EventKind::PullClosed
            | EventKind::QuestionAsked
            | EventKind::QuestionAnswered
            | EventKind::Controlled
            | EventKind::SerenaReminded
            | EventKind::Notified
            | EventKind::RoundClosed
            | EventKind::Checkpoint
            | EventKind::TeamEnded) => Ok(Self::Event(kind)),
            EventKind::Lost => Err(UnknownKeyword::of::<EventKind>(text)),
        }
    }
}

impl TryFrom<String> for LostKind {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::from_str(&text)
    }
}

/// Why a record is missing in [`HistoryEvent::Lost`], as the writer or capture path reports the cause.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    Display,
    EnumString,
    IntoStaticStr,
    VariantArray,
    VariantNames,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<LostCause>)]
pub enum LostCause {
    /// The writer queue was full.
    QueueFull,
    /// The history database or writer was unavailable.
    Unavailable,
    /// The disk was full.
    WriteDiskFull,
    /// The database was locked past the busy timeout.
    WriteBusy,
    /// The database or directory was read-only.
    WriteReadOnly,
    /// A filesystem I/O error occurred.
    WriteIo,
    /// The database was corrupt.
    WriteCorrupt,
    /// The database refused the record.
    WriteRefused,
    /// The record could not be encoded.
    WriteEncoding,
    /// Another SQLite error occurred.
    WriteOther,
    /// The launch head could not be read from git.
    CaptureHead,
    /// The run changes could not be read from git.
    CaptureChanges,
    /// The gate post-command state could not be captured.
    CaptureGate,
    /// A questions file could not be read.
    CaptureQuestions,
    /// The clock could not give a valid timestamp.
    CaptureClock,
    /// An event could not be built from the daemon's state.
    CaptureEvent,
    /// A configured secret occurred in a structured identity.
    SecretIdentity,
}

impl Keyword for LostCause {
    const WHAT: &'static str = "cause of a lost record";
}

impl LostCause {
    /// The keyword as a static string slice.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

/// The keyword of a [`HistoryEvent`], as the ledger keeps it in its `kind` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumString, IntoStaticStr, VariantArray, VariantNames)]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<EventKind>)]
pub enum EventKind {
    /// [`HistoryEvent::SplitDecision`].
    SplitDecision,
    /// [`HistoryEvent::Gate`].
    Gate,
    /// [`HistoryEvent::Checked`].
    Checked,
    /// [`HistoryEvent::PullOpened`].
    PullOpened,
    /// [`HistoryEvent::PullPushed`].
    PullPushed,
    /// [`HistoryEvent::PullReady`].
    PullReady,
    /// [`HistoryEvent::ReviewAsked`].
    ReviewAsked,
    /// [`HistoryEvent::ReviewSubmitted`].
    ReviewSubmitted,
    /// A finding decision recorded with its evidence.
    FindingExplained,
    /// A finding decision recorded with its evidence.
    FindingAccepted,
    /// A finding decision recorded with its evidence.
    FindingRejected,
    /// A finding decision recorded with its evidence.
    FindingRaised,
    /// [`HistoryEvent::SecondOpinionAsked`].
    SecondOpinionAsked,
    /// An unsuccessful independent assignment, including its replacement or exhaustion.
    SecondOpinionEnded,
    /// [`HistoryEvent::FindingConfirmed`].
    FindingConfirmed,
    /// [`HistoryEvent::FindingNotConfirmed`].
    FindingNotConfirmed,

    /// [`HistoryEvent::FixPassStarted`].
    FixPassStarted,
    /// [`HistoryEvent::PullApproved`].
    PullApproved,
    /// [`HistoryEvent::PullMerged`].
    PullMerged,
    /// [`HistoryEvent::PullHandedOver`].
    PullHandedOver,
    /// [`HistoryEvent::PullClosed`].
    PullClosed,
    /// [`HistoryEvent::QuestionAsked`].
    QuestionAsked,
    /// [`HistoryEvent::QuestionAnswered`].
    QuestionAnswered,
    /// [`HistoryEvent::Controlled`].
    Controlled,
    /// [`HistoryEvent::SerenaReminded`].
    SerenaReminded,
    /// [`HistoryEvent::Notified`].
    Notified,
    /// [`HistoryEvent::RoundClosed`].
    RoundClosed,
    /// [`HistoryEvent::TeamEnded`].
    TeamEnded,
    /// [`HistoryEvent::Checkpoint`].
    Checkpoint,
    /// [`HistoryEvent::Lost`].
    Lost,
}

impl Keyword for EventKind {
    const WHAT: &'static str = "kind of event";
}

/// What followed the checks before a review found issues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum CheckOutcome {
    /// The round went back to the team to fix them.
    SentBack {
        /// The pass of the checks that starts, counted from 1.
        pass: NonZeroU32,
        /// How many passes the checks allow before they ask the human.
        of: u32,
    },
    /// The human was asked what the issues are worth.
    AskedHuman {
        /// Why they were asked.
        reason: AskReason,
        /// The number of the questions that name the issues.
        question: NonZeroU32,
    },
    /// The human had allowed every one of them: the reviews go on.
    Allowed,
}

/// The actor selected by the split approval policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Display)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum SplitDecision {
    /// The harness approved the complete plan.
    Approved,
    /// The coordinator must correct the saved fault.
    Corrected,
    /// The human must decide in a numbered questions file.
    Asked,
}

/// One happening of a round or a team. The variants are the payload of the ledger: a name or a field of one is a format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryEvent {
    /// The harness decided what happens to a coordinator split proposal.
    SplitDecision {
        /// Coordinator task that submitted the proposal.
        task: TaskId,
        /// Original item, before splitting.
        item: ItemId,
        /// Policy outcome.
        decision: SplitDecision,
        /// Completed send-backs, retained across restarts.
        corrections: u32,
        /// Questions number when a human decision is required.
        question: Option<NonZeroU32>,
        /// Catalog fault or the scope change requiring a decision; empty on approval.
        reason: String,
    },
    /// The gate ran for a task; the time of the record is when it ended.
    Gate {
        /// The task whose worktree the gate ran in.
        task: TaskId,
        /// When the gate began to run, after any wait for its turn.
        started_at: Timestamp,
        /// What the daemon recorded about it: the head, the tree, the outcome and the file of its output.
        record: GateRecord,
    },
    /// The checks before a review found issues.
    Checked {
        /// The pull request, when there is one.
        pr: Option<PrNumber>,
        /// The head that was checked.
        head: CommitId,
        /// Each issue, in a line.
        issues: Vec<String>,
        /// What followed.
        outcome: CheckOutcome,
    },
    /// A pull request was opened.
    PullOpened {
        /// Its number.
        number: PrNumber,
        /// Its branch.
        branch: BranchName,
        /// The head it was opened at.
        head: CommitId,
        /// Its title.
        title: String,
        /// Its description, whole.
        body: String,
    },
    /// The branch of a pull request was pushed.
    PullPushed {
        /// The pull request.
        pr: PrNumber,
        /// The new head.
        head: CommitId,
    },
    /// A pull request was marked ready for review.
    PullReady {
        /// The pull request.
        pr: PrNumber,
    },
    /// A reviewer was asked for a review.
    ReviewAsked {
        /// The pull request.
        pr: PrNumber,
        /// The review pass: `0` for the first review, then one more for each fix pass.
        pass: u32,
        /// The head to review.
        head: CommitId,
        /// The reviewer.
        reviewer: InvestigatorName,
        /// The reviewer's task.
        task: TaskId,
        /// The free investigators outside the team considered for the review, in configuration order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        among: Vec<InvestigatorName>,
    },
    /// A reviewer submitted a review.
    ReviewSubmitted {
        /// The pull request.
        pr: PrNumber,
        /// The review pass, as in [`HistoryEvent::ReviewAsked`].
        pass: u32,
        /// The reviewer.
        reviewer: InvestigatorName,
        /// The reviewer's task.
        task: TaskId,
        /// The verdict.
        verdict: ReviewVerdict,
        /// The report, whole.
        report: String,
    },
    /// A finding decision and its evidence.
    FindingExplained {
        /// The pull request.
        pr: PrNumber,
        /// The permanent finding number.
        number: NonZeroU32,
        /// The review or fix pass.
        pass: u32,
        /// The lead or verifier.
        by: AgentName,
        /// The reason, including the target severity when raised.
        why: String,
    },
    /// A finding decision and its evidence.
    FindingAccepted {
        /// The pull request.
        pr: PrNumber,
        /// The permanent finding number.
        number: NonZeroU32,
        /// The review or fix pass.
        pass: u32,
        /// The lead or verifier.
        by: AgentName,
        /// The reason, including the target severity when raised.
        why: String,
    },
    /// A finding decision and its evidence.
    FindingRejected {
        /// The pull request.
        pr: PrNumber,
        /// The permanent finding number.
        number: NonZeroU32,
        /// The review or fix pass.
        pass: u32,
        /// The lead or verifier.
        by: AgentName,
        /// The reason, including the target severity when raised.
        why: String,
    },
    /// A finding decision and its evidence.
    FindingRaised {
        /// The pull request.
        pr: PrNumber,
        /// The permanent finding number.
        number: NonZeroU32,
        /// The review or fix pass.
        pass: u32,
        /// The lead or verifier.
        by: AgentName,
        /// The reason, including the target severity when raised.
        why: String,
    },
    /// A second opinion was requested for a blocker.
    SecondOpinionAsked {
        /// The pull request.
        pr: PrNumber,
        /// The permanent finding number.
        number: NonZeroU32,
        /// The fix pass that requested the opinion.
        pass: u32,
        /// The selected independent investigator.
        by: AgentName,
        /// The lead's reason for disputing the blocker.
        why: String,
    },
    /// An assigned second opinion ended without an answer.
    SecondOpinionEnded {
        /// The pull request.
        pr: PrNumber,
        /// The permanent finding number.
        number: NonZeroU32,
        /// The fix pass that requested the opinion.
        pass: u32,
        /// The selected independent investigator.
        by: AgentName,
        /// The unsuccessful run and its catalogued cause.
        why: String,
        /// Assignment number, counted from one; the third exhausts replacements.
        attempt: NonZeroU32,
    },
    /// An independent investigator confirmed a blocker.
    FindingConfirmed {
        /// The pull request.
        pr: PrNumber,
        /// The permanent finding number.
        number: NonZeroU32,
        /// The fix pass that requested the opinion.
        pass: u32,
        /// The selected independent investigator.
        by: AgentName,
        /// The investigator's evidence that the blocker holds.
        why: String,
    },
    /// An independent investigator did not confirm a blocker.
    FindingNotConfirmed {
        /// The pull request.
        pr: PrNumber,
        /// The permanent finding number.
        number: NonZeroU32,
        /// The fix pass that requested the opinion.
        pass: u32,
        /// The selected independent investigator.
        by: AgentName,
        /// The investigator's evidence that the blocker does not hold.
        why: String,
    },
    /// A fix pass started: the reviews asked for changes and the team gets their findings.
    FixPassStarted {
        /// The pull request.
        pr: PrNumber,
        /// The fix pass, counted from 1.
        pass: NonZeroU32,
        /// How many fix passes the item has before the human is asked.
        of: u32,
        /// The findings sent to the team, whole.
        findings: String,
    },
    /// Both reviews approved.
    PullApproved {
        /// The pull request.
        pr: PrNumber,
    },
    /// A pull request was merged.
    PullMerged {
        /// The pull request.
        pr: PrNumber,
        /// The merge commit; `None` when the remote did not say.
        commit: Option<CommitId>,
    },
    /// An approved pull request was handed to the human (`--no-merge`).
    PullHandedOver {
        /// The pull request.
        pr: PrNumber,
    },
    /// A pull request was closed without a merge.
    PullClosed {
        /// The pull request.
        pr: PrNumber,
    },
    /// A task asked the human questions.
    QuestionAsked {
        /// The task.
        task: TaskId,
        /// The number of the questions, counted from 1 for each task.
        number: NonZeroU32,
        /// The questions file, whole.
        text: String,
    },
    /// The human answered questions.
    QuestionAnswered {
        /// The task.
        task: TaskId,
        /// The number of the questions.
        number: NonZeroU32,
        /// The questions file with the verdicts, whole.
        text: String,
        /// The channel the answer came through.
        via: AnsweredVia,
        /// Who answered; absent means the human.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<DecidedBy>,
    },
    /// The human controlled a task or a team.
    Controlled {
        /// Which control.
        action: ControlAction,
        /// What it was aimed at.
        target: Target,
        /// Who sent it.
        by: Client,
        /// The tasks it reached.
        tasks: Vec<TaskId>,
        /// Who decided the control; absent means the human.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decided_by: Option<DecidedBy>,
    },
    /// A run with Serena was told, once in its session, to find code with Serena.
    SerenaReminded {
        /// The task whose run it was.
        task: TaskId,
        /// The run it was told in.
        run: RunId,
        /// The searches of code without Serena the session had made when it was told.
        searches: u64,
        /// The number of the run's step at which it was told; the calls of Serena after it are the ones from there on.
        step: u32,
        /// The model CLI that made them.
        cli: CliKind,
    },
    /// A notification was sent to the human.
    Notified {
        /// The task it is about, when it is about one.
        task: Option<TaskId>,
        /// Its title.
        title: String,
        /// Its text.
        body: String,
    },
    /// A round closed.
    RoundClosed {
        /// The round.
        round: RoundId,
        /// How it ended.
        end: RoundEnd,
    },
    /// A team ended.
    TeamEnded {},
    /// A point of a round to go on from: the state of a holder's work after a step, with a snapshot of its worktree.
    Checkpoint {
        /// The round.
        round: RoundId,
        /// The item of the round, when it has one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<ItemId>,
        /// The holder whose worktree the checkpoint keeps.
        task: TaskId,
        /// The kind of work the checkpoint keeps; a record written before the other jobs had checkpoints names none and is an
        /// item.
        #[serde(default)]
        job: CheckpointJob,
        /// The tier of the holder.
        tier: Tier,
        /// The step the checkpoint was taken after.
        cause: CheckpointCause,
        /// The pull request of the round, when there is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pull_request: Option<PrNumber>,
        /// The tip of the branch in the holder's worktree; `None` when git could not say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<CommitId>,
        /// Whether the pull request is a draft.
        draft: bool,
        /// The phase of the item.
        phase: PhaseKind,
        /// The review pass, as in [`HistoryEvent::ReviewAsked`]; `None` before the first review was asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review_pass: Option<u32>,
        /// The fix pass, when the team is fixing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fix_pass: Option<u32>,
        /// The reference of the snapshot of the worktree; `None` when it could not be taken.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<String>,
        /// What is to be done, what is done and what is left; absent in a checkpoint without it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<CheckpointContent>,
    },
    /// A record the history could not write: the writer notes what is missing and why, when it can write again.
    Lost {
        /// The task the missing record was for, when its rounds are resolved from the task's latest run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<TaskId>,
        /// The kind of the missing record, as the ledger names kinds (`step`, `run_end`, `pull_merged`, ...).
        what: LostKind,
        /// Why it is missing, as the writer reports the cause (`write_disk_full`, `write_refused`, ...).
        cause: LostCause,
        /// What went wrong, in a line, with its causes.
        detail: String,
    },
}

/// An event with when it happened and whom it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRecord {
    /// When it happened.
    pub at: Timestamp,
    /// The team.
    pub team: TeamId,
    /// The rounds it belongs to, oldest first: the daemon records `TeamEnded` with all the rounds of the team; empty when no round applies.
    pub rounds: Vec<RoundId>,
    /// What happened.
    pub event: HistoryEvent,
}

impl HistoryEvent {
    /// The keyword of the event.
    #[must_use]
    pub const fn kind(&self) -> EventKind {
        match self {
            Self::SplitDecision { .. } => EventKind::SplitDecision,
            Self::Gate { .. } => EventKind::Gate,
            Self::Checked { .. } => EventKind::Checked,
            Self::PullOpened { .. } => EventKind::PullOpened,
            Self::PullPushed { .. } => EventKind::PullPushed,
            Self::PullReady { .. } => EventKind::PullReady,
            Self::ReviewAsked { .. } => EventKind::ReviewAsked,
            Self::ReviewSubmitted { .. } => EventKind::ReviewSubmitted,
            Self::FindingExplained { .. } => EventKind::FindingExplained,
            Self::FindingAccepted { .. } => EventKind::FindingAccepted,
            Self::FindingRejected { .. } => EventKind::FindingRejected,
            Self::FindingRaised { .. } => EventKind::FindingRaised,
            Self::SecondOpinionAsked { .. } => EventKind::SecondOpinionAsked,
            Self::SecondOpinionEnded { .. } => EventKind::SecondOpinionEnded,
            Self::FindingConfirmed { .. } => EventKind::FindingConfirmed,
            Self::FindingNotConfirmed { .. } => EventKind::FindingNotConfirmed,

            Self::FixPassStarted { .. } => EventKind::FixPassStarted,
            Self::PullApproved { .. } => EventKind::PullApproved,
            Self::PullMerged { .. } => EventKind::PullMerged,
            Self::PullHandedOver { .. } => EventKind::PullHandedOver,
            Self::PullClosed { .. } => EventKind::PullClosed,
            Self::QuestionAsked { .. } => EventKind::QuestionAsked,
            Self::QuestionAnswered { .. } => EventKind::QuestionAnswered,
            Self::Controlled { .. } => EventKind::Controlled,
            Self::SerenaReminded { .. } => EventKind::SerenaReminded,
            Self::Notified { .. } => EventKind::Notified,
            Self::RoundClosed { .. } => EventKind::RoundClosed,
            Self::TeamEnded {} => EventKind::TeamEnded,
            Self::Checkpoint { .. } => EventKind::Checkpoint,
            Self::Lost { .. } => EventKind::Lost,
        }
    }

    /// What makes the event the same event when it is recorded twice, within its kind and team: a pull request opened,
    /// a head pushed, a review asked. `None` for what can happen again as often as it likes (a gate, a control, a
    /// notification).
    #[must_use]
    pub fn key(&self) -> Option<String> {
        match self {
            Self::SplitDecision {
                task,
                item,
                decision,
                corrections,
                question,
                ..
            } => Some(format!(
                "task {task} item {item} {decision} correction {corrections} question {question:?}"
            )),
            Self::Gate { .. }
            | Self::Checked { .. }
            | Self::Controlled { .. }
            | Self::SerenaReminded { .. }
            | Self::Notified { .. }
            | Self::Checkpoint { .. }
            | Self::Lost { .. } => None,
            Self::PullOpened { number: pr, .. }
            | Self::PullReady { pr }
            | Self::PullApproved { pr }
            | Self::PullMerged { pr, .. }
            | Self::PullHandedOver { pr }
            | Self::PullClosed { pr } => Some(format!("pr {pr}")),
            Self::PullPushed { pr, head } => Some(format!("pr {pr} head {}", head.as_str())),
            Self::ReviewAsked { pr, pass, reviewer, .. } | Self::ReviewSubmitted { pr, pass, reviewer, .. } => {
                Some(format!("pr {pr} pass {pass} reviewer {}", reviewer.as_str()))
            }
            Self::FindingExplained {
                pr, number, pass, by, ..
            }
            | Self::FindingAccepted {
                pr, number, pass, by, ..
            }
            | Self::FindingRejected {
                pr, number, pass, by, ..
            }
            | Self::FindingRaised {
                pr, number, pass, by, ..
            }
            | Self::SecondOpinionAsked {
                pr, number, pass, by, ..
            }
            | Self::SecondOpinionEnded {
                pr, number, pass, by, ..
            }
            | Self::FindingConfirmed {
                pr, number, pass, by, ..
            }
            | Self::FindingNotConfirmed {
                pr, number, pass, by, ..
            } => Some(format!("pr {pr} finding {number} pass {pass} by {by}")),
            Self::FixPassStarted { pr, pass, .. } => Some(format!("pr {pr} fix pass {pass}")),
            Self::QuestionAsked { task, number, .. } | Self::QuestionAnswered { task, number, .. } => {
                Some(format!("task {} questions {number}", task.as_str()))
            }
            Self::RoundClosed { round, .. } => Some(format!("round {}", round.as_str())),
            Self::TeamEnded {} => Some("team".to_owned()),
        }
    }

    /// Every free text of the event, with the name of its field, to redact and to cut. The name is what a [`Cut`]
    /// lists.
    ///
    /// [`Cut`]: super::Cut
    pub fn texts_mut(&mut self) -> Vec<(&'static str, &mut String)> {
        match self {
            Self::SplitDecision { reason, .. } => vec![("reason", reason)],
            Self::Checked { issues, .. } => issues.iter_mut().map(|issue| ("issues", issue)).collect(),
            Self::PullOpened { title, body, .. } | Self::Notified { title, body, .. } => {
                vec![("title", title), ("body", body)]
            }
            Self::ReviewSubmitted { report, .. } => vec![("report", report)],
            Self::FindingExplained { why, .. }
            | Self::FindingAccepted { why, .. }
            | Self::FindingRejected { why, .. }
            | Self::FindingRaised { why, .. }
            | Self::SecondOpinionAsked { why, .. }
            | Self::SecondOpinionEnded { why, .. }
            | Self::FindingConfirmed { why, .. }
            | Self::FindingNotConfirmed { why, .. } => vec![("why", why)],
            Self::Lost { detail, .. } => vec![("detail", detail)],
            Self::FixPassStarted { findings, .. } => vec![("findings", findings)],
            Self::Checkpoint {
                content: Some(content), ..
            } => vec![
                ("meant", &mut content.meant),
                ("done", &mut content.done),
                ("left", &mut content.left),
            ],
            Self::QuestionAsked { text, .. } | Self::QuestionAnswered { text, .. } => vec![("text", text)],
            Self::Gate { .. }
            | Self::PullPushed { .. }
            | Self::PullReady { .. }
            | Self::ReviewAsked { .. }
            | Self::PullApproved { .. }
            | Self::PullMerged { .. }
            | Self::PullHandedOver { .. }
            | Self::PullClosed { .. }
            | Self::Controlled { .. }
            | Self::SerenaReminded { .. }
            | Self::RoundClosed { .. }
            | Self::Checkpoint { content: None, .. }
            | Self::TeamEnded {} => Vec::new(),
        }
    }

    /// The identities in the event — the strings a reader must find as they were written — which a credential must not
    /// occur in: a record that has one is not written.
    #[must_use]
    pub fn identities(&self) -> Vec<&str> {
        match self {
            Self::Gate { task, record, .. } => {
                let mut found = vec![task.as_str(), record.result.head.as_str()];
                found.extend(record.result.log.as_path().to_str());
                found
            }
            Self::Checked { head, .. } | Self::PullPushed { head, .. } => vec![head.as_str()],
            Self::PullOpened { branch, head, .. } => vec![branch.as_str(), head.as_str()],
            Self::ReviewAsked {
                head,
                reviewer,
                task,
                among,
                ..
            } => {
                let mut found = vec![head.as_str(), reviewer.as_str(), task.as_str()];
                found.extend(among.iter().map(InvestigatorName::as_str));
                found
            }
            Self::ReviewSubmitted { reviewer, task, .. } => vec![reviewer.as_str(), task.as_str()],
            Self::FindingExplained { by, .. }
            | Self::FindingAccepted { by, .. }
            | Self::FindingRejected { by, .. }
            | Self::FindingRaised { by, .. }
            | Self::SecondOpinionAsked { by, .. }
            | Self::SecondOpinionEnded { by, .. }
            | Self::FindingConfirmed { by, .. }
            | Self::FindingNotConfirmed { by, .. } => vec![by.as_str()],
            Self::PullMerged { commit, .. } => commit.iter().map(CommitId::as_str).collect(),
            Self::SplitDecision { task, .. } | Self::QuestionAsked { task, .. } | Self::SerenaReminded { task, .. } => {
                vec![task.as_str()]
            }
            Self::QuestionAnswered { task, by, .. } => {
                let mut found = vec![task.as_str()];
                push_decided_by(&mut found, by.as_ref());
                found
            }
            Self::Controlled {
                target,
                by,
                tasks,
                decided_by,
                ..
            } => {
                let mut found = vec![match target {
                    Target::Team(id) => id.as_str(),
                    Target::Task(id) => id.as_str(),
                    Target::Round(id) => id.as_str(),
                }];
                match by {
                    Client::Cli => {}
                    Client::Dashboard { login } => found.push(login.as_str()),
                    Client::Run { task } => found.push(task.as_str()),
                }
                found.extend(tasks.iter().map(TaskId::as_str));
                push_decided_by(&mut found, decided_by.as_ref());
                found
            }
            Self::Notified { task, .. } | Self::Lost { task, .. } => task.iter().map(TaskId::as_str).collect(),
            Self::RoundClosed { round, .. } => vec![round.as_str()],
            Self::Checkpoint {
                round,
                task,
                head,
                snapshot,
                ..
            } => {
                let mut found = vec![round.as_str(), task.as_str()];
                found.extend(head.iter().map(CommitId::as_str));
                found.extend(snapshot.iter().map(String::as_str));
                found
            }
            Self::PullReady { .. }
            | Self::FixPassStarted { .. }
            | Self::PullApproved { .. }
            | Self::PullHandedOver { .. }
            | Self::PullClosed { .. }
            | Self::TeamEnded {} => Vec::new(),
        }
    }
}

/// Adds the identity carried by `decided_by` to `found`, when it is not the human.
fn push_decided_by<'a>(found: &mut Vec<&'a str>, decided_by: Option<&'a DecidedBy>) {
    match decided_by {
        Some(DecidedBy::Supervisor { name }) => found.push(name.as_str()),
        Some(DecidedBy::Run { task }) => found.push(task.as_str()),
        None | Some(DecidedBy::Human) => {}
    }
}
