//! A task started again in a new session: what the state keeps of it, and how it reads a state written before it.

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::run::{Run, RunEnd, RunState};
use super::values::Timestamp;
use crate::decide::ladder::Trouble;
use crate::ids::{RoundId, TaskId};
use crate::kinds::Role;

/// Renewals of one task, recorded by [`State::renew_task`](super::State::renew_task): how many times it was started in a new
/// session after its runs went bad, and when the last renewal happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Renewals {
    /// How many times the task was started in a new session of its agent again; a hand-over to another agent begins a
    /// session too, and is not counted here.
    used: u32,
    /// When the last renewal or hand-over happened.
    at: Timestamp,
    /// How many runs the task had when it was last started anew or handed over: the runs after them belong to the new
    /// session, and the session the task had before it is not resumed any more.
    after_runs: usize,
    /// Why the task was last started anew.
    reason: Trouble,
    /// The questions the human was asked what becomes of the task after the last step of the ladder; `None` until then,
    /// and in a state written before such questions existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asked: Option<NonZeroU32>,
    /// Since when the work of the member's task is owed to its team's lead, which is still to be told of it; `None`
    /// when nothing is owed, and in a state written before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lead_owed: Option<Timestamp>,
    /// Whether the ladder gave the work of the member's task to its team's lead; kept after the lead was told, so that the
    /// task is not taken for one the human stopped by hand. Absent when not, and in a state written before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    given_to_lead: bool,
    /// Whether the team is still owed notice of a busy hand-over, including across a restart.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    busy_notice_owed: bool,
    /// The size in tokens of the context that outgrew the agent's bound and ended the session, kept until the new session
    /// begins, so that its prompt can name it after a restart; `None` for a renewal of any other trouble, and in a state
    /// written before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_tokens: Option<u64>,
    /// The question the human was asked whether the task, an overdue member, gets one more session in its round; `None`
    /// until it was asked, and in a state written before such questions were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    round_overdue_question: Option<NonZeroU32>,
}

impl Renewals {
    /// How many times the task was started in a new session again.
    #[must_use]
    pub const fn used(&self) -> u32 {
        self.used
    }

    /// When the last renewal happened.
    #[must_use]
    pub const fn at(&self) -> Timestamp {
        self.at
    }

    /// The size in tokens of the context that outgrew the agent's bound and ended the session, when the renewal is for the
    /// bound; `None` otherwise and in a state written before it was kept.
    #[must_use]
    pub const fn context_tokens(&self) -> Option<u64> {
        self.context_tokens
    }

    /// Records the size in tokens of the context that ended the session.
    pub(super) const fn keep_context_tokens(&mut self, tokens: u64) {
        self.context_tokens = Some(tokens);
    }

    /// The question the human was asked whether the overdue member gets one more session, if it was asked.
    #[must_use]
    pub const fn round_overdue_question(&self) -> Option<NonZeroU32> {
        self.round_overdue_question
    }

    /// Records that the human was asked, in questions `question`, whether the overdue member gets one more session.
    pub(super) const fn ask_round_overdue(&mut self, question: NonZeroU32) {
        self.round_overdue_question = Some(question);
    }

    /// Why the task was last started anew.
    #[must_use]
    pub const fn reason(&self) -> Trouble {
        self.reason
    }

    /// The questions the human was asked what becomes of the task after the last step of the ladder, if it was.
    #[must_use]
    pub const fn asked(&self) -> Option<NonZeroU32> {
        self.asked
    }

    /// Records that the human was asked, in questions `question`, what becomes of the task after the last step.
    pub(super) const fn ask(&mut self, question: NonZeroU32) {
        self.asked = Some(question);
    }

    /// Whether the work of the member's task is owed to its team's lead, still to be told.
    #[must_use]
    pub const fn lead_owed(&self) -> bool {
        self.lead_owed.is_some()
    }

    /// Whether the ladder gave the work of the member's task, which has `runs` runs, to its team's lead, told or not yet; a
    /// state written before the gift was kept still says so while the lead is owed. The gift ends with the first run the
    /// task begins after it: what the task does then is not the lead's.
    #[must_use]
    pub const fn given_to_lead(&self, runs: usize) -> bool {
        (self.given_to_lead || self.lead_owed.is_some()) && self.awaits_run(runs)
    }

    /// Records that the work of the member's task is owed to its team's lead from `at`, or nothing any more (`None`); the
    /// gift itself stays recorded.
    pub(super) const fn owe_lead(&mut self, at: Option<Timestamp>) {
        self.lead_owed = at;
        if at.is_some() {
            self.given_to_lead = true;
        }
    }

    /// Whether the team is still owed notice of the busy hand-over.
    #[must_use]
    pub const fn busy_notice_owed(&self) -> bool {
        self.busy_notice_owed
    }

    /// Keeps or clears the team-message obligation of the busy hand-over.
    pub(super) const fn owe_busy_notice(&mut self, owed: bool) {
        self.busy_notice_owed = owed;
    }

    /// Whether a task with `runs` runs has begun no run since it was last started anew.
    pub(super) const fn awaits_run(&self, runs: usize) -> bool {
        runs <= self.after_runs
    }

    /// The renewals of a task started anew for the first time, at `at`, for `reason`, after its first `after_runs` runs.
    pub(super) const fn first(at: Timestamp, reason: Trouble, after_runs: usize) -> Self {
        Self {
            used: 1,
            at,
            reason,
            after_runs,
            asked: None,
            lead_owed: None,
            given_to_lead: false,
            busy_notice_owed: false,
            context_tokens: None,
            round_overdue_question: None,
        }
    }

    /// The session boundary of a task handed over to another agent for the first time at `at`, after `reason` made its
    /// first `after_runs` runs go bad: no new session of the task's agent is counted.
    pub(super) const fn handed_over(at: Timestamp, reason: Trouble, after_runs: usize) -> Self {
        Self {
            used: 0,
            at,
            reason,
            after_runs,
            asked: None,
            lead_owed: None,
            given_to_lead: false,
            busy_notice_owed: false,
            context_tokens: None,
            round_overdue_question: None,
        }
    }

    /// The session boundary a hand-over records at `at`, for `reason`, after the first `after_runs` runs: the count of
    /// new sessions stays.
    pub(super) const fn hand_over(&mut self, at: Timestamp, reason: Trouble, after_runs: usize) {
        self.given_to_lead = false;
        self.at = at;
        self.reason = reason;
        self.after_runs = after_runs;
    }

    /// The renewal the member records: one more was used, at `at`, for `reason`, after its first `after_runs` runs.
    pub(super) fn record(&mut self, at: Timestamp, reason: Trouble, after_runs: usize) {
        self.given_to_lead = false;
        self.used = self.used.saturating_add(1);
        self.at = at;
        self.reason = reason;
        self.after_runs = after_runs;
    }
}

/// The runs of the session the task was last started anew in, or all of them when `renewals` is none.
pub(super) fn runs_since<'a>(runs: &'a [Run], renewals: Option<&Renewals>) -> &'a [Run] {
    match renewals {
        None => runs,
        Some(renewals) => runs.get(renewals.after_runs..).unwrap_or(&[]),
    }
}

/// The most `[replacement] new_sessions` of a task: a configuration above it is refused.
const MAX_RENEWALS: u32 = 10;

/// The renewals a task may have: `0` to 10.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct RenewalLimit(u32);

/// A number the renewals of a task cannot have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{value} new sessions per task is not a limit: it is 0 to {MAX_RENEWALS}")]
pub struct InvalidRenewalLimit {
    /// The refused number.
    pub value: u32,
}

impl RenewalLimit {
    /// A limit of `value` new sessions per task.
    ///
    /// # Errors
    /// [`InvalidRenewalLimit`] above 10.
    pub fn new(value: u32) -> Result<Self, InvalidRenewalLimit> {
        if value <= MAX_RENEWALS {
            Ok(Self(value))
        } else {
            Err(InvalidRenewalLimit { value })
        }
    }

    /// The number of new sessions per task this limit allows.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for RenewalLimit {
    type Error = InvalidRenewalLimit;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<RenewalLimit> for u32 {
    fn from(limit: RenewalLimit) -> Self {
        limit.get()
    }
}

impl Default for RenewalLimit {
    fn default() -> Self {
        // One new session per task, the decision the human made on 20.11.2026.
        Self(1)
    }
}

/// Why a renewal was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RenewalError {
    /// The renewal is not after the task's last run: it is of a state that was changed by hand or by a mistake.
    #[error("a renewal at {at} does not follow the run that started at {started_at}")]
    NotAfterTheLastRun {
        /// When the renewal was asked for.
        at: Timestamp,
        /// When the task's last run started.
        started_at: Timestamp,
    },
    /// The renewal is before every run of its task: no run went bad before it.
    #[error("a renewal at {at} is before every run of its task")]
    BeforeEveryRun {
        /// When the renewal says the task was started anew.
        at: Timestamp,
    },
}

/// Why [`State::renew_task`](super::State::renew_task) refused to start a task anew.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RenewTaskError {
    /// The task is not in the state.
    #[error("task {task} is not in the state")]
    NoTask {
        /// The task.
        task: TaskId,
    },
    /// The task's role is never started anew by the ladder: a worker serves one request, a reviewer one review. The
    /// one exception is the retry of a run that reported `STATUS: FAILED` without a tool call, which applies to every
    /// role.
    #[error("task {task} is a {role} and is never started in a new session")]
    Role {
        /// The task.
        task: TaskId,
        /// Its role.
        role: Role,
    },
    /// The task has no renewals to keep its overdue session in: it was never started anew.
    #[error("task {task} has no renewals to keep an overdue session in")]
    NoRenewals {
        /// The task.
        task: TaskId,
    },
    /// The renewal does not fit the task's runs.
    #[error("task {task} cannot be started anew")]
    Renewal {
        /// The task.
        task: TaskId,
        /// What the renewal refused.
        source: RenewalError,
    },
}

/// What the round limit counted when it cut an overdue round: the minutes the round had gone on and the limit it went
/// past. The fields are named so that the two numbers cannot be exchanged where a cut is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoundCut {
    /// The whole minutes the round had gone on at the cut, as the round clock counted them.
    pub minutes: u64,
    /// The `[limits] round_minutes` the round went past, in minutes.
    pub limit: u64,
}

/// The overdue session of a task: the round the round limit cut, the minutes it went on and the limit it went past when
/// it was cut, and when the session began (the `at` of the task's renewals then). It is kept on the member, beside its
/// renewals, so that the briefing of the session says what the cut said, also after a restart of the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverdueRound {
    /// The round that was overdue.
    round: RoundId,
    /// The minutes the round went on when it was cut, as the round clock counted them.
    minutes: u64,
    /// The `[limits] round_minutes` the round went past, in minutes.
    limit: u64,
    /// When the session began.
    at: Timestamp,
    /// How many past holders the task had when the session began: a hand-over after it makes the session not pending,
    /// also one in the same second as the session's start. Absent in a state written before it, and then `0`.
    #[serde(default)]
    holders: usize,
}

impl OverdueRound {
    /// The overdue session of `round`, cut after `minutes` against `limit`, which began at `at`.
    pub(crate) const fn new(round: RoundId, cut: RoundCut, at: Timestamp, holders: usize) -> Self {
        Self {
            round,
            minutes: cut.minutes,
            limit: cut.limit,
            at,
            holders,
        }
    }

    /// How many past holders the task had when the session began.
    #[must_use]
    pub const fn holders(&self) -> usize {
        self.holders
    }

    /// The round that was overdue.
    #[must_use]
    pub const fn round(&self) -> &RoundId {
        &self.round
    }

    /// The minutes the round went on when it was cut.
    #[must_use]
    pub const fn minutes(&self) -> u64 {
        self.minutes
    }

    /// The `[limits] round_minutes` the round went past, in minutes.
    #[must_use]
    pub const fn limit(&self) -> u64 {
        self.limit
    }

    /// When the session began.
    #[must_use]
    pub const fn at(&self) -> Timestamp {
        self.at
    }
}

/// Checks that the renewal of `renewals` follows a run of `runs`: a task is started anew after a run of it went bad. A
/// renewal after the last run is the state between the ladder's decision and the run of the new session; a busy hand-over
/// may also happen before the task's first run (`after_runs == 0`, `used == 0`).
pub(super) fn check_renewals(renewals: &Renewals, runs: &[Run]) -> Result<(), RenewalError> {
    let at = renewals.at();
    if renewals.reason == Trouble::Busy && renewals.used == 0 && renewals.after_runs == 0 {
        return Ok(());
    }
    match runs.first() {
        Some(first) if first.started_at().as_utc() <= at.as_utc() && renewals.after_runs <= runs.len() => Ok(()),
        Some(_) | None => Err(RenewalError::BeforeEveryRun { at }),
    }
}

/// The trouble whose retries the ladder decides from the run of a task that ended.
pub(super) fn trouble_of(end: &RunEnd) -> Option<Trouble> {
    match end {
        RunEnd::NoStatus { .. } => Some(Trouble::NoStatus),
        RunEnd::Hung => Some(Trouble::Hang),
        RunEnd::TurnLimit => Some(Trouble::TurnLimit),
        RunEnd::Reported { .. } | RunEnd::QuotaExhausted { .. } | RunEnd::RateLimited | RunEnd::Stopped => None,
    }
}

/// How many runs since the last renewal ended with `trouble` in a row.
pub(super) fn bad_runs_in_a_row(runs: &[Run], renewals: Option<&Renewals>, trouble: Trouble) -> u32 {
    let count = runs_since(runs, renewals)
        .iter()
        .rev()
        .take_while(|run| match run.state() {
            RunState::Ended { end, .. } => trouble_of(end) == Some(trouble),
            RunState::Running => false,
        })
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}
