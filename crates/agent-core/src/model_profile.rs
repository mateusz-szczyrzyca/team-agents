//! Pure per-model delivery, time, usage and problem summaries from read-only history facts.

use crate::decide::ladder::Trouble;
use crate::history::EndKind;
use crate::ids::{AgentName, RoundId};
use crate::kinds::{CliKind, Role};
use crate::state::{RoundEnd, Timestamp};

#[cfg(test)]
mod tests;

/// The recorded reason for handing the owner's task to another model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoverReason {
    /// A reason understood by the task renewal protocol.
    Known(Trouble),
    /// An older or replacement row supplied no reason.
    Replacement,
    /// An unknown word retained for forward compatibility.
    Unrecognised(String),
}

impl HandoverReason {
    /// Parses a historical reason, preserving absent and unrecognised values.
    #[must_use]
    pub fn parse(_word: Option<&str>) -> Self {
        Self::Replacement
    }
}

/// A handover already matched to the owner, task and closed round's interval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoverFact {
    /// Why the task was handed over.
    pub reason: HandoverReason,
    /// The owner's task had reported DONE in this round before the handover.
    pub owner_done_before: bool,
}

/// Whether the owner was responsible for a handover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoverBlame {
    /// The model failed to finish its work.
    ItsFault,
    /// An external cause or an already completed task caused the handover.
    NotItsFault,
}

/// Delivery classification for the owner of a closed round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundOutcome {
    /// Approved or merged without a handover.
    DeliveredAlone,
    /// At least one handover was the owner's fault.
    TakenItsFault,
    /// Handed over, with none blamed on the owner.
    TakenNotItsFault,
    /// Closed without approval, merge or handover.
    Abandoned,
}

/// One owner run, including unfinished runs for the runs-per-item count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSpan {
    /// When the run started.
    pub started: Timestamp,
    /// When it ended; absent spans contribute no work time.
    pub ended: Option<Timestamp>,
}

/// Facts of one closed round, selected by its opening time and attributed to its first eligible owner.
#[derive(Debug, Clone, PartialEq)]
pub struct RoundFacts {
    /// The closed item round.
    pub round: RoundId,
    /// Agent of its first member, worker or solo run, or first coordinator run as fallback.
    pub owner: AgentName,
    /// Role of that ownership run.
    pub role: Role,
    /// CLI of that ownership run.
    pub cli: CliKind,
    /// How the round closed.
    pub end: RoundEnd,
    /// Start of the round and of its time-to-delivery measurements.
    pub opened: Timestamp,
    /// Time of the round_closed record.
    pub closed: Timestamp,
    /// First pull_opened record.
    pub draft_at: Option<Timestamp>,
    /// First pull_ready record.
    pub ready_at: Option<Timestamp>,
    /// First review request of the lowest review pass.
    pub review_asked_at: Option<Timestamp>,
    /// First pull_approved record.
    pub approved_at: Option<Timestamp>,
    /// Number of fix passes linked to this round.
    pub fix_passes: u32,
    /// Handovers matched to this owner and its task during the round.
    pub handovers: Vec<HandoverFact>,
    /// All runs of the owner linked to the round.
    pub owner_runs: Vec<RunSpan>,
    /// Owner-task failed gates before its first passing gate.
    pub gates_failed_before_pass: u32,
    /// Checks records with nonempty issues.
    pub checks_with_issues: u32,
    /// Questions asked by the owner task.
    pub questions: u32,
    /// Controls targeting the owner task.
    pub controls: u32,
    /// Total cost of owner runs; absent when any run lacks a cost.
    pub cost_usd: Option<f64>,
}

/// One ended run started in the selected range, with its own task-attributed commit cuts.
#[derive(Debug, Clone, PartialEq)]
pub struct RunFact {
    /// Agent that performed the run.
    pub agent: AgentName,
    /// Role of the run.
    pub role: Role,
    /// How the run ended.
    pub how: EndKind,
    /// Reported output tokens; absent is distinct from zero.
    pub tokens_written: Option<u64>,
    /// Reported final context tokens.
    pub last_context: Option<u64>,
    /// Command, tool_call, bus_call and file_edit steps.
    pub tool_calls: u32,
    /// Steps with a failed outcome.
    pub failed_calls: u32,
    /// Steps with an explicit outcome, across all kinds.
    pub calls_with_outcome: u32,
    /// Commit cuts while this run held its task.
    pub commit_cuts: u32,
}

/// Closed-round delivery counts; absent as a group when the row owns no closed round.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Delivery {
    /// Rounds approved or merged without any handover.
    pub delivered_alone: u64,
    /// Rounds with a handover blamed on the owner.
    pub taken_its_fault: u64,
    /// Rounds with only external handovers.
    pub taken_not_its_fault: u64,
    /// Rounds closed without delivery or handover.
    pub abandoned: u64,
    /// Delivered / (delivered + taken at fault), whole percent rounded down.
    pub score: Option<u8>,
    /// Delivered rounds that needed no fix pass.
    pub first_review_approved: u64,
    /// Average fix passes over delivered rounds.
    pub fix_passes: Option<f64>,
}

/// Lower medians over delivered rounds; times are whole minutes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ItemTimes {
    /// Minutes from round opening to first draft PR.
    pub to_draft: Option<u64>,
    /// Minutes from round opening to first ready PR.
    pub to_ready: Option<u64>,
    /// Minutes from first review request to first approval.
    pub review_to_approval: Option<u64>,
    /// Minutes from round opening to merged closure.
    pub to_merge: Option<u64>,
    /// Sum of ended owner-run durations per round, in minutes.
    pub work: Option<u64>,
    /// Number of owner runs per delivered round.
    pub runs_per_item: Option<u64>,
}

/// Statistics over runs that report one usage column.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReportedUsage {
    /// Arithmetic mean of reported values.
    pub average: Option<f64>,
    /// Lower median of reported values.
    pub median: Option<u64>,
    /// Number of reporting runs; total runs is RunUsage::runs.
    pub reported: u64,
}

/// Run counts, usage coverage and tool statistics.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RunUsage {
    /// Ended runs started in the range.
    pub runs: u64,
    /// Output tokens with coverage.
    pub tokens_written: ReportedUsage,
    /// Final context tokens with coverage.
    pub last_context: ReportedUsage,
    /// Total delivered owner-run cost / delivered rounds; missing if any cost is unknown.
    pub cost_per_delivered_item: Option<f64>,
    /// Tool calls divided by ended runs.
    pub tool_calls_per_run: Option<f64>,
    /// Failed / explicit outcomes, whole percent; absent without outcomes.
    pub failed_tool_calls: Option<u8>,
}

/// Model failures counted over runs and averaged over delivered or at-fault rounds.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OwnProblems {
    /// Runs ending without a status line.
    pub no_status: u64,
    /// Runs ending at their turn limit.
    pub turn_limit: u64,
    /// Runs stopped by the watchdog.
    pub hung: u64,
    /// Handovers blamed on this owner.
    pub handovers: u64,
    /// Commit cuts during this model's runs.
    pub commit_cuts: u64,
    /// Average failed gates before first pass over eligible rounds.
    pub failed_gates: Option<f64>,
    /// Average checks with issues over eligible rounds.
    pub checks_with_issues: Option<f64>,
    /// Average questions over eligible rounds.
    pub questions: Option<f64>,
    /// Average human controls over eligible rounds.
    pub controls: Option<f64>,
}

/// Provider failures never charged to the delivery score.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProviderProblems {
    /// Runs ending at the provider rate limit.
    pub rate_limited: u64,
    /// Runs ending with provider quota exhausted.
    pub quota_exhausted: u64,
}

/// One agent and role with at least one ended run in the selected range.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileRow {
    /// Model agent name.
    pub agent: AgentName,
    /// Role shared by these facts.
    pub role: Role,
    /// Closed-round delivery; absent when no round is owned.
    pub delivery: Option<Delivery>,
    /// Delivery and work time medians.
    pub times: ItemTimes,
    /// Run usage, cost and tool statistics.
    pub usage: RunUsage,
    /// Problems attributable to the model.
    pub own: OwnProblems,
    /// Provider failures kept separate from model failures.
    pub provider: ProviderProblems,
}

/// Attributes a handover, exempting a task that had already reported DONE.
#[must_use]
pub fn blame(_handover: &HandoverFact) -> HandoverBlame {
    HandoverBlame::NotItsFault
}

/// Classifies delivery, with at-fault handovers taking precedence over external ones and closure.
#[must_use]
pub fn outcome(_round: &RoundFacts) -> RoundOutcome {
    RoundOutcome::Abandoned
}

/// Returns the lower middle of sorted values, sorting the supplied slice in place.
#[must_use]
pub fn median(_values: &mut [u64]) -> Option<u64> {
    None
}

/// Aggregates already selected facts, ordered by score descending, delivery descending, then agent name.
///
/// The reader supplies closed rounds selected by opening time and ended runs selected by start time.
/// Rows exist only for keys in runs. No history is read or changed here.
#[must_use]
pub fn profile_rows(_rounds: &[RoundFacts], _runs: &[RunFact]) -> Vec<ProfileRow> {
    Vec::new()
}
