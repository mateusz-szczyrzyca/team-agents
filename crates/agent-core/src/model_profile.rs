//! Pure per-model delivery, time, usage and problem summaries from read-only history facts.

use std::collections::BTreeMap;

use crate::decide::ladder::Trouble;
use crate::history::EndKind;
use crate::ids::{AgentName, RoundId};
use crate::kinds::{CliKind, Role};
use crate::state::{RoundEnd, Timestamp};

/// Seconds in the whole-minute units used by item-time statistics.
const SECONDS_PER_MINUTE: u64 = 60;

/// Weight of the high 32-bit half when converting an unsigned count to a floating statistic.
const HIGH_HALF_WEIGHT: f64 = 4_294_967_296.0;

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
    pub fn parse(word: Option<&str>) -> Self {
        match word {
            None => Self::Replacement,
            Some(word) => match word.parse() {
                Ok(trouble) => Self::Known(trouble),
                // Unknown reasons are historical facts, not a refusal to read the history.
                Err(strum::ParseError::VariantNotFound) => Self::Unrecognised(word.to_owned()),
            },
        }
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
    /// Time of the `round_closed` record.
    pub closed: Timestamp,
    /// First `pull_opened` record.
    pub draft_at: Option<Timestamp>,
    /// First `pull_ready` record.
    pub ready_at: Option<Timestamp>,
    /// First review request of the lowest review pass.
    pub review_asked_at: Option<Timestamp>,
    /// First `pull_approved` record.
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
    /// Command, `tool_call`, `bus_call` and `file_edit` steps.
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
    /// Number of reporting runs; total runs is [`RunUsage::runs`].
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

/// Attributes a handover, exempting only `round_overdue` after the task reported DONE.
#[must_use]
pub fn blame(handover: &HandoverFact) -> HandoverBlame {
    if handover.owner_done_before && handover.reason == HandoverReason::Known(Trouble::RoundOverdue) {
        return HandoverBlame::NotItsFault;
    }
    match &handover.reason {
        HandoverReason::Known(
            Trouble::NoStatus
            | Trouble::Hang
            | Trouble::TurnLimit
            | Trouble::NoToolCall
            | Trouble::Failed
            | Trouble::RoundOverdue,
        ) => HandoverBlame::ItsFault,
        HandoverReason::Known(
            Trouble::Busy
            | Trouble::DaemonDown
            | Trouble::ContextBound
            | Trouble::Human
            | Trouble::Swap
            | Trouble::Shift
            | Trouble::AccountChanged,
        )
        | HandoverReason::Replacement
        | HandoverReason::Unrecognised(_) => HandoverBlame::NotItsFault,
    }
}

/// Classifies delivery, with at-fault handovers taking precedence over external ones and closure.
#[must_use]
pub fn outcome(round: &RoundFacts) -> RoundOutcome {
    if round
        .handovers
        .iter()
        .any(|handover| blame(handover) == HandoverBlame::ItsFault)
    {
        return RoundOutcome::TakenItsFault;
    }
    if !round.handovers.is_empty() {
        return RoundOutcome::TakenNotItsFault;
    }
    match round.end {
        RoundEnd::Merged | RoundEnd::Approved => RoundOutcome::DeliveredAlone,
        RoundEnd::Abandoned => RoundOutcome::Abandoned,
    }
}

/// Returns the lower middle of sorted values, sorting the supplied slice in place.
#[must_use]
pub fn median(values: &mut [u64]) -> Option<u64> {
    values.sort_unstable();
    values.get(values.len().saturating_sub(1) / 2).copied()
}

/// Aggregates already selected facts, ordered by score descending, delivery descending, then agent name.
///
/// The reader supplies closed rounds selected by opening time and ended runs selected by start time.
/// Rows exist only for keys in runs. No history is read or changed here.
#[must_use]
pub fn profile_rows(rounds: &[RoundFacts], runs: &[RunFact]) -> Vec<ProfileRow> {
    let mut groups: BTreeMap<_, Inputs<'_>> = BTreeMap::new();
    for run in runs {
        groups.entry((&run.agent, run.role)).or_default().runs.push(run);
    }
    for round in rounds {
        if let Some(group) = groups.get_mut(&(&round.owner, round.role)) {
            group.rounds.push(round);
        }
    }
    let mut rows: Vec<_> = groups
        .into_iter()
        .map(|((agent, role), input)| profile_row(agent, role, &input))
        .collect();
    rows.sort_by(|a, b| {
        let rank = |row: &ProfileRow| {
            row.delivery
                .as_ref()
                .map_or((None, 0), |d| (d.score, d.delivered_alone))
        };
        rank(b)
            .cmp(&rank(a))
            .then_with(|| a.agent.cmp(&b.agent))
            .then_with(|| a.role.cmp(&b.role))
    });
    rows
}

/// Borrowed facts grouped once by agent and role to avoid rescanning the entire input per row.
#[derive(Debug, Default)]
struct Inputs<'a> {
    /// Closed rounds owned by this model and role.
    rounds: Vec<&'a RoundFacts>,
    /// Ended runs of this model and role.
    runs: Vec<&'a RunFact>,
}

fn profile_row(agent: &AgentName, role: Role, input: &Inputs<'_>) -> ProfileRow {
    let delivered: Vec<_> = input
        .rounds
        .iter()
        .copied()
        .filter(|round| outcome(round) == RoundOutcome::DeliveredAlone)
        .collect();
    let rated: Vec<_> = input
        .rounds
        .iter()
        .copied()
        .filter(|round| {
            matches!(
                outcome(round),
                RoundOutcome::DeliveredAlone | RoundOutcome::TakenItsFault
            )
        })
        .collect();
    ProfileRow {
        agent: agent.clone(),
        role,
        delivery: delivery(&input.rounds, &delivered),
        times: item_times(&delivered),
        usage: run_usage(&input.runs, &delivered),
        own: own_problems(input, &rated),
        provider: ProviderProblems {
            rate_limited: count(input.runs.iter().filter(|run| run.how == EndKind::RateLimited)),
            quota_exhausted: count(input.runs.iter().filter(|run| run.how == EndKind::QuotaExhausted)),
        },
    }
}

fn delivery(rounds: &[&RoundFacts], delivered: &[&RoundFacts]) -> Option<Delivery> {
    if rounds.is_empty() {
        return None;
    }
    let delivered_alone = count(delivered.iter());
    let taken_its_fault = count(
        rounds
            .iter()
            .filter(|round| outcome(round) == RoundOutcome::TakenItsFault),
    );
    Some(Delivery {
        delivered_alone,
        taken_its_fault,
        taken_not_its_fault: count(
            rounds
                .iter()
                .filter(|round| outcome(round) == RoundOutcome::TakenNotItsFault),
        ),
        abandoned: count(rounds.iter().filter(|round| outcome(round) == RoundOutcome::Abandoned)),
        score: percent(delivered_alone, delivered_alone.saturating_add(taken_its_fault)),
        first_review_approved: count(delivered.iter().filter(|round| round.fix_passes == 0)),
        fix_passes: average(delivered.iter().map(|round| f64::from(round.fix_passes))),
    })
}

fn item_times(delivered: &[&RoundFacts]) -> ItemTimes {
    ItemTimes {
        to_draft: median_of(
            delivered
                .iter()
                .filter_map(|r| r.draft_at.map(|end| minutes(r.opened, end))),
        ),
        to_ready: median_of(
            delivered
                .iter()
                .filter_map(|r| r.ready_at.map(|end| minutes(r.opened, end))),
        ),
        review_to_approval: median_of(delivered.iter().filter_map(|r| {
            r.review_asked_at
                .zip(r.approved_at)
                .map(|(start, end)| minutes(start, end))
        })),
        to_merge: median_of(
            delivered
                .iter()
                .filter(|r| r.end == RoundEnd::Merged)
                .map(|r| minutes(r.opened, r.closed)),
        ),
        work: median_of(delivered.iter().map(|r| {
            r.owner_runs
                .iter()
                .filter_map(|span| span.ended.map(|end| seconds(span.started, end)))
                .fold(0_u64, u64::saturating_add)
                / SECONDS_PER_MINUTE
        })),
        runs_per_item: median_of(delivered.iter().map(|r| count(r.owner_runs.iter()))),
    }
}

fn run_usage(runs: &[&RunFact], delivered: &[&RoundFacts]) -> RunUsage {
    let costs: Option<Vec<_>> = delivered.iter().map(|round| round.cost_usd).collect();
    RunUsage {
        runs: count(runs.iter()),
        tokens_written: reported(runs.iter().filter_map(|run| run.tokens_written)),
        last_context: reported(runs.iter().filter_map(|run| run.last_context)),
        cost_per_delivered_item: costs.and_then(|values| average(values.into_iter())),
        tool_calls_per_run: average(runs.iter().map(|run| f64::from(run.tool_calls))),
        failed_tool_calls: percent(
            runs.iter()
                .map(|run| u64::from(run.failed_calls))
                .fold(0_u64, u64::saturating_add),
            runs.iter()
                .map(|run| u64::from(run.calls_with_outcome))
                .fold(0_u64, u64::saturating_add),
        ),
    }
}

fn own_problems(input: &Inputs<'_>, rated: &[&RoundFacts]) -> OwnProblems {
    OwnProblems {
        no_status: count(input.runs.iter().filter(|run| run.how == EndKind::NoStatus)),
        turn_limit: count(input.runs.iter().filter(|run| run.how == EndKind::TurnLimit)),
        hung: count(input.runs.iter().filter(|run| run.how == EndKind::Hung)),
        handovers: count(
            input
                .rounds
                .iter()
                .flat_map(|round| &round.handovers)
                .filter(|handover| blame(handover) == HandoverBlame::ItsFault),
        ),
        commit_cuts: input
            .runs
            .iter()
            .map(|run| u64::from(run.commit_cuts))
            .fold(0_u64, u64::saturating_add),
        failed_gates: average(rated.iter().map(|r| f64::from(r.gates_failed_before_pass))),
        checks_with_issues: average(rated.iter().map(|r| f64::from(r.checks_with_issues))),
        questions: average(rated.iter().map(|r| f64::from(r.questions))),
        controls: average(rated.iter().map(|r| f64::from(r.controls))),
    }
}

fn reported(values: impl Iterator<Item = u64>) -> ReportedUsage {
    let mut values: Vec<_> = values.collect();
    ReportedUsage {
        average: average(values.iter().copied().map(as_float)),
        median: median(&mut values),
        reported: count(values.iter()),
    }
}

fn median_of(values: impl Iterator<Item = u64>) -> Option<u64> {
    median(&mut values.collect::<Vec<_>>())
}

fn count<T>(values: impl Iterator<Item = T>) -> u64 {
    values.fold(0_u64, |total, _| total.saturating_add(1))
}

fn average(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, count) = values.fold((0.0, 0_u64), |(sum, count), value| {
        (sum + value, count.saturating_add(1))
    });
    if count == 0 { None } else { Some(sum / as_float(count)) }
}

// Split into exactly convertible halves; only the required f64 statistic can round.
fn as_float(value: u64) -> f64 {
    let [high0, high1, high2, high3, low0, low1, low2, low3] = value.to_be_bytes();
    f64::from(u32::from_be_bytes([high0, high1, high2, high3])) * HIGH_HALF_WEIGHT
        + f64::from(u32::from_be_bytes([low0, low1, low2, low3]))
}

fn percent(part: u64, total: u64) -> Option<u8> {
    if total == 0 {
        return None;
    }
    // Cross multiplication in u128 preserves whole-percent flooring without a lossy cast.
    (0..=100_u8)
        .rev()
        .find(|value| u128::from(*value) * u128::from(total) <= u128::from(part) * 100)
}

fn seconds(start: Timestamp, end: Timestamp) -> u64 {
    if end <= start {
        return 0;
    }
    (end.as_utc() - start.as_utc()).unsigned_abs().as_secs()
}

fn minutes(start: Timestamp, end: Timestamp) -> u64 {
    seconds(start, end) / SECONDS_PER_MINUTE
}
