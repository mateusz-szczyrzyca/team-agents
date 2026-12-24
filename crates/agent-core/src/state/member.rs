//! Members: an agent or investigator and the task it works in, with the task's status, runs and questions.

use std::collections::HashSet;
use std::fmt;
use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::StopCause;
use super::checked::CheckedMut;
use super::holding;
use super::idle_cause::IdleCause;
use super::plan::{LostTitle, PlanKeeping, PlanReason, RunningPlanCheck};
use super::question::{AnswerBeforeQuestion, AnsweredVia, Question};
use super::renewal::{self, RoundCut};
use super::run::{Run, RunEnd, RunError, RunState};
use super::values::{CommitId, SessionId, Timestamp};
use crate::config::AbsolutePath;
use crate::decide::control::DecidedBy;
use crate::decide::ladder;
use crate::ids::{AgentName, InvestigatorName, ItemId, RoundId, RunId, TaskId};
use crate::kinds::Tier;
use crate::status::{InvalidTransition, StatusMachine, TaskStatus};

/// Keeps the persisted member shape unchanged until a human hand-over occurs.
fn no_human_handovers<T: Default + PartialEq>(count: &T) -> bool {
    *count == T::default()
}

/// Who works in a task: a normal agent, a worker or an investigator, by the tier of the configuration they are in.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "tier", content = "name", rename_all = "snake_case", deny_unknown_fields)]
pub enum Participant {
    /// A normal agent.
    Normal(AgentName),
    /// A worker.
    Worker(AgentName),
    /// An investigator.
    Investigator(InvestigatorName),
}

impl fmt::Display for Participant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.name(), self.tier())
    }
}

impl Participant {
    /// The tier the participant is configured in.
    #[must_use]
    pub const fn tier(&self) -> Tier {
        match self {
            Self::Normal(_) => Tier::Normal,
            Self::Worker(_) => Tier::Worker,
            Self::Investigator(_) => Tier::Investigator,
        }
    }

    /// The participant's name as an agent name: the configuration has one namespace for all three tiers, and the bus
    /// addresses each of them by it.
    #[must_use]
    pub fn agent_name(&self) -> AgentName {
        match self {
            Self::Normal(name) | Self::Worker(name) => name.clone(),
            Self::Investigator(name) => AgentName::from(name),
        }
    }

    /// The participant's name; the configuration has one namespace for all three tiers.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Normal(name) | Self::Worker(name) => name.as_str(),
            Self::Investigator(name) => name.as_str(),
        }
    }
}

/// A participant and its task: the status of the task, its runs and its rounds of questions.
///
/// The status changes only through [`Member::transition`]; runs and questions are added and ended through the
/// methods below, which keep them in order: at most the last run is going, at most the last question is open, and
/// question rounds count 1, 2, 3, … Reading a state checks the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Member {
    /// The task's ID.
    task: TaskId,
    /// Who works in it.
    agent: Participant,
    /// Where the task is in its life.
    status: TaskStatus,
    /// Why the task is stopped or waiting; absent otherwise and in older states.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    idle: Option<IdleCause>,
    /// Its runs, oldest first.
    runs: Vec<Run>,
    /// Completed run seconds under the current holder; absent in legacy states.
    #[serde(default, skip_serializing_if = "worked_is_zero")]
    lead_worked_secs: u64,
    /// Its rounds of questions, oldest first.
    questions: Vec<Question>,
    /// What the daemon keeps of the task's plan; `None` for a task created before plans.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "serialize_member_plan")]
    plan: Option<PlanKeeping>,
    /// Whether `plan` was created under step judging (`#163` or newer); omitted for tasks created before `#163`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    plan_judging: bool,
    /// Step checks refused because they ran the gate, kept on the member when `plan` is absent so legacy tasks deliver
    /// the notice once without enabling plan send-backs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    refused_gate: Vec<(ItemId, String)>,
    /// A finished run whose command checks or plan settlement are in progress; `None` when none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    running_check: Option<RunningPlanCheck>,
    /// How many times the task was started in a new session again; `None` until it is, and for a task of a state
    /// written before renewals existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    renewals: Option<renewal::Renewals>,
    /// The round in which the task got its one new session for an overdue round; `None` until then, and in a state
    /// written before it was kept. Kept here, not in [`renewal::Renewals`], which is `Copy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    overdue_round: Option<renewal::OverdueRound>,
    /// The agents that held the task before the one that holds it now, oldest first; empty until it is handed over.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    past_holders: Vec<holding::Holding>,
    /// Human-selected hand-overs; zero is omitted to preserve legacy serialized states.
    #[serde(default, skip_serializing_if = "no_human_handovers")]
    human_handovers: usize,
    /// When the task began to wait for its agent, which runs another task at its limit; `None` when it does not wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    waiting_since: Option<Timestamp>,
    /// The last run of the previous holder; omitted for tasks written before holder boundaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    holder_after_run: Option<RunId>,
    /// The role of the task; omitted for legacy states and reviewer tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<crate::kinds::Role>,
    /// When the harness closed this member as taken over by its lead; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    released_to_lead: Option<Timestamp>,
    /// The commit hash at which the coordinator was last told of unpublished work; `None` until it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coordinator_notified_tip: Option<CommitId>,
}

/// Preserve the old serialized shape when no work has accrued.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde predicates must take a reference."
)]
fn worked_is_zero(seconds: &u64) -> bool {
    *seconds == 0
}

/// Why a task begins a new session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionStart {
    /// The ladder starts it anew in a new session of its agent: counted in [`renewal::Renewals::used`].
    Renewal,
    /// Another agent took it over: its session begins, and no new session of the agent is counted.
    HandOver,
}

/// How a [`Member`] is read; see [`checked!`].
#[derive(Deserialize)]
#[serde(remote = "Member", deny_unknown_fields)]
struct MemberWire {
    /// See [`Member`].
    task: TaskId,
    /// See [`Member`].
    agent: Participant,
    /// See [`Member`].
    status: TaskStatus,
    /// See [`Member`]; a member written without runs has none.
    #[serde(default)]
    runs: Vec<Run>,
    /// Completed work defaults to zero for states written before shifts.
    #[serde(default)]
    lead_worked_secs: u64,
    /// See [`Member`]; a member written without questions has none.
    #[serde(default)]
    questions: Vec<Question>,
    /// See [`Member`].
    #[serde(default)]
    plan: Option<PlanKeeping>,
    /// See [`Member`].
    #[serde(default)]
    plan_judging: bool,
    /// See [`Member`].
    #[serde(default)]
    refused_gate: Vec<(ItemId, String)>,
    /// See [`Member`].
    #[serde(default)]
    running_check: Option<RunningPlanCheck>,
    /// See [`Member`]; a member written before renewals existed has none.
    #[serde(default)]
    renewals: Option<renewal::Renewals>,
    /// See [`Member`].
    #[serde(default)]
    overdue_round: Option<renewal::OverdueRound>,
    /// See [`Member`]; a member written before waits existed has none.
    #[serde(default)]
    waiting_since: Option<Timestamp>,
    /// See [`Member`]; a member written before hand-overs existed has none.
    #[serde(default)]
    past_holders: Vec<holding::Holding>,
    /// Human-selected hand-overs, excluded from the harness replacement allowance.
    #[serde(default)]
    human_handovers: usize,
    /// See [`Member`]; legacy tasks have no holder boundary.
    #[serde(default)]
    holder_after_run: Option<RunId>,
    /// See [`Member`].
    #[serde(default)]
    role: Option<crate::kinds::Role>,
    /// See [`Member`]; absent on states written before released-to-lead tracking.
    #[serde(default)]
    released_to_lead: Option<Timestamp>,
    /// See [`Member`]; absent on states written before coordinator-notified-tip tracking.
    #[serde(default)]
    coordinator_notified_tip: Option<CommitId>,
    /// See [`Member`]; absent on states written before idle-cause tracking.
    #[serde(default)]
    idle: Option<IdleCause>,
}

/// Serializes a member's [`PlanKeeping`] while storing its `judging` marker in `plan_judging` on the enclosing
/// [`Member`], so the inner `plan` object preserves its `0.35.0` shape.
fn serialize_member_plan<T, S>(plan: &T, serializer: S) -> Result<S::Ok, S::Error>
where
    T: std::borrow::Borrow<Option<PlanKeeping>>,
    S: serde::Serializer,
{
    let stripped = plan.borrow().as_ref().map(PlanKeeping::without_judging_marker);
    stripped.serialize(serializer)
}

impl<'de> serde::Deserialize<'de> for Member {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = MemberWire::deserialize(deserializer)?;
        value.sync_plan_judging();
        check_member(&value).map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}

/// A member inside a state or a team, to change through its operations only.
///
/// It reads like a [`Member`] (it dereferences to one) but is not a `&mut Member`: the member cannot be overwritten
/// with another one, so its task and its agent stay as the crew and the state checked them.
pub type MemberMut<'a> = CheckedMut<'a, Member>;

impl CheckedMut<'_, Member> {
    /// See [`Member::transition`].
    ///
    /// # Errors
    /// [`InvalidTransition`] when the status's table does not allow the change.
    pub fn transition(&mut self, next: TaskStatus) -> Result<(), InvalidTransition<TaskStatus>> {
        self.value.transition(next)
    }

    /// See [`Member::fail_git_boundary`].
    pub fn fail_git_boundary(&mut self) -> bool {
        self.value.fail_git_boundary()
    }

    /// See [`Member::begin_run`].
    ///
    /// # Errors
    /// [`RunError::AlreadyRunning`] when a run is going; [`RunError::DuplicateRun`] when the task has a run with
    /// this ID.
    pub fn begin_run(&mut self, id: RunId, at: Timestamp, session: Option<SessionId>) -> Result<(), RunError> {
        self.value.begin_run(id, at, session)
    }

    /// See [`Member::release_to_lead`].
    pub fn release_to_lead(&mut self, at: Timestamp) {
        self.value.release_to_lead(at);
    }

    /// See [`Member::set_coordinator_notified_tip`].
    pub fn set_coordinator_notified_tip(&mut self, tip: Option<CommitId>) {
        self.value.set_coordinator_notified_tip(tip);
    }

    /// See [`Member::set_idle`].
    pub const fn set_idle(&mut self, cause: Option<IdleCause>) {
        self.value.set_idle(cause);
    }

    /// See [`Member::coordinator_notified_tip`].
    #[must_use]
    pub fn coordinator_notified_tip(&self) -> Option<&CommitId> {
        self.value.coordinator_notified_tip()
    }

    /// See [`Member::renew`].
    ///
    /// # Errors
    /// [`NotAfterTheLastRun`](super::RenewalError::NotAfterTheLastRun) when no run of the task started before `at`.
    pub(crate) fn renew(&mut self, trouble: ladder::Trouble, at: Timestamp) -> Result<bool, renewal::RenewalError> {
        self.value.renew(trouble, at)
    }

    /// Records the size in tokens that ended the session of the renewal the member has; nothing when it has none.
    pub(crate) fn keep_context_tokens(&mut self, tokens: u64) {
        self.value.keep_context_tokens(tokens);
    }

    /// See [`Member::begin_holder_session`].
    ///
    /// # Errors
    /// [`NotAfterTheLastRun`](super::RenewalError::NotAfterTheLastRun) when no run of the task started before `at`.
    pub(crate) fn begin_holder_session(
        &mut self,
        trouble: ladder::Trouble,
        at: Timestamp,
    ) -> Result<bool, renewal::RenewalError> {
        self.value.begin_holder_session(trouble, at)
    }

    /// See [`Member::ask_after_last_step`].
    ///
    /// # Errors
    /// [`NotAfterTheLastRun`](super::RenewalError::NotAfterTheLastRun) when no run of the task started before `at`.
    pub(crate) fn ask_after_last_step(
        &mut self,
        trouble: ladder::Trouble,
        question: NonZeroU32,
        at: Timestamp,
    ) -> Result<bool, renewal::RenewalError> {
        self.value.ask_after_last_step(trouble, question, at)
    }

    /// See [`Member::owe_lead`].
    ///
    /// # Errors
    /// [`NotAfterTheLastRun`](super::RenewalError::NotAfterTheLastRun) when no run of the task started before `at`.
    pub(crate) fn owe_lead(&mut self, trouble: ladder::Trouble, at: Timestamp) -> Result<bool, renewal::RenewalError> {
        self.value.owe_lead(trouble, at)
    }

    /// See [`Member::owe_busy_notice`].
    pub(crate) fn owe_busy_notice(&mut self, owed: bool) {
        self.value.owe_busy_notice(owed);
    }

    /// See [`Member::record_overdue_round`].
    pub(crate) fn record_overdue_round(&mut self, round: RoundId, cut: RoundCut) -> bool {
        self.value.record_overdue_round(round, cut)
    }

    /// See [`Member::lead_told`].
    pub(crate) fn lead_told(&mut self) {
        self.value.lead_told();
    }

    /// See [`Member::held_task`].
    pub(crate) fn held_task(&mut self, holder: Participant, at: Timestamp) {
        self.value.held_task(holder, at);
    }

    /// Excludes a human-selected hand-over from the harness replacement allowance.
    pub(crate) fn record_human_handover(&mut self) {
        self.value.record_human_handover();
    }

    /// See [`Member::start_waiting`].
    pub(crate) fn start_waiting(&mut self, at: Timestamp) -> Timestamp {
        self.value.start_waiting(at)
    }

    /// See [`Member::attach_session`].
    ///
    /// # Errors
    /// [`RunError::NotRunning`] when no run is going.
    pub fn attach_session(&mut self, session: SessionId) -> Result<(), RunError> {
        self.value.attach_session(session)
    }

    /// Forgets the session of the current run. See [`Member::forget_unnamed_session`].
    ///
    /// # Errors
    /// [`RunError::NotRunning`] when no run is going.
    pub fn forget_unnamed_session(&mut self) -> Result<(), RunError> {
        self.value.forget_unnamed_session()
    }

    /// See [`Member::note_used_tool`].
    ///
    /// # Errors
    /// [`RunError::NotRunning`] when no run is going.
    pub fn note_used_tool(&mut self, used_tool: bool) -> Result<(), RunError> {
        self.value.note_used_tool(used_tool)
    }

    /// See [`Member::end_run`].
    ///
    /// # Errors
    /// [`RunError::NotRunning`] when no run is going; [`RunError::EndsBeforeStart`] when `at` is before the run
    /// started.
    pub fn end_run(&mut self, at: Timestamp, end: RunEnd) -> Result<(), RunError> {
        self.value.end_run(at, end)
    }

    /// See [`Member::ask_question`].
    ///
    /// # Errors
    /// [`QuestionError`]: the last questions are open, their number is not the next one, or the numbers are used up.
    pub fn ask_question(&mut self, question: Question) -> Result<(), QuestionError> {
        self.value.ask_question(question)
    }

    /// See [`Member::relocate_question`].
    ///
    /// # Errors
    /// [`QuestionError::NoSuchQuestions`] when the task asked no questions with `number`.
    pub fn relocate_question(&mut self, number: NonZeroU32, file: AbsolutePath) -> Result<(), QuestionError> {
        self.value.relocate_question(number, file)
    }

    /// See [`Member::answer_question`].
    ///
    /// # Errors
    /// [`QuestionError::NoSuchQuestions`], [`QuestionError::AlreadyAnswered`], or
    /// [`QuestionError::AnswerBeforeQuestion`].
    pub fn answer_question(
        &mut self,
        number: NonZeroU32,
        at: Timestamp,
        via: AnsweredVia,
        by: Option<DecidedBy>,
    ) -> Result<(), QuestionError> {
        self.value.answer_question(number, at, via, by)
    }

    /// See [`Member::send_back`].
    pub fn send_back(&mut self, reason: PlanReason) {
        self.value.send_back(reason);
    }

    /// See [`Member::keep_lost_titles`].
    pub fn keep_lost_titles(&mut self, titles: Vec<LostTitle>) {
        self.value.keep_lost_titles(titles);
    }

    /// See [`Member::plan_asked`].
    pub fn plan_asked(&mut self, question: NonZeroU32) {
        self.value.plan_asked(question);
    }

    /// See [`Member::renew_overdue_session`].
    pub(crate) fn renew_overdue_session(&mut self) -> bool {
        self.value.renew_overdue_session()
    }

    /// See [`Member::take_plan_reason`].
    pub fn take_plan_reason(&mut self) -> Option<PlanReason> {
        self.value.take_plan_reason()
    }

    /// See [`Member::add_plan_refused_gate`].
    pub fn add_plan_refused_gate(&mut self, step: ItemId, command: String) {
        self.value.add_plan_refused_gate(step, command);
    }

    /// See [`Member::take_plan_refused_gate`].
    pub fn take_plan_refused_gate(&mut self) -> Vec<(ItemId, String)> {
        self.value.take_plan_refused_gate()
    }

    /// See [`Member::send_back_once_more`].
    pub fn send_back_once_more(&mut self) {
        self.value.send_back_once_more();
    }

    /// See [`Member::accept_plan`].
    pub fn accept_plan(&mut self) {
        self.value.accept_plan();
    }

    /// See [`Member::plan_answered`].
    pub fn plan_answered(&mut self, question: NonZeroU32) {
        self.value.plan_answered(question);
    }

    /// See [`Member::take_unread_plan_answers`].
    pub fn take_unread_plan_answers(&mut self) -> Option<NonZeroU32> {
        self.value.take_unread_plan_answers()
    }

    /// Records task-authored steps written before this run.
    pub fn record_seeded_steps(&mut self, steps: Vec<super::plan::SeededStep>) {
        if let Some(plan) = &mut self.value.plan {
            plan.record_seeded_steps(steps);
        }
    }

    /// See [`Member::release_plan`].
    pub fn release_plan(&mut self) {
        self.value.release_plan();
    }

    /// See [`Member::set_plan_running_check`].
    pub fn set_plan_running_check(&mut self, check: Option<RunningPlanCheck>) {
        self.value.set_plan_running_check(check);
    }
}

/// Why questions could not be added or answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QuestionError {
    /// The last questions are still open: answer them first.
    #[error("questions number {number} are still open")]
    StillOpen {
        /// The number of the open questions.
        number: NonZeroU32,
    },
    /// Questions are numbered 1, 2, 3, …: this is not the next number.
    #[error("the next questions number is {expected}, not {got}")]
    WrongNumber {
        /// The next number.
        expected: NonZeroU32,
        /// The refused number.
        got: NonZeroU32,
    },
    /// The last possible number was asked and answered: there is no number after it.
    #[error("questions number {last} was the last possible number; the task cannot ask more")]
    NumbersExhausted {
        /// The last number, the largest a questions file can have.
        last: NonZeroU32,
    },
    /// The task has no such questions.
    #[error("the task has no questions number {number}")]
    NoSuchQuestions {
        /// The number asked for.
        number: NonZeroU32,
    },
    /// The questions were answered already.
    #[error("questions number {number} are already answered")]
    AlreadyAnswered {
        /// The number of the questions.
        number: NonZeroU32,
    },
    /// The answer is earlier than the question.
    #[error(transparent)]
    AnswerBeforeQuestion(#[from] AnswerBeforeQuestion),
}

/// Why a member's runs or questions are out of order, found when reading a state.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MemberError {
    /// Human handovers cannot outnumber the recorded holders they replaced.
    #[error("task {task}: {handovers} human handovers exceed its {holders} past holders")]
    HumanHandovers {
        /// The task whose history is inconsistent.
        task: TaskId,
        /// The persisted count of human handovers.
        handovers: usize,
        /// The number of recorded past holders.
        holders: usize,
    },
    /// A run that is not the last is still going.
    #[error("task {task}: run {run} is still going but is not the last")]
    RunningNotLast {
        /// The task.
        task: TaskId,
        /// The run.
        run: RunId,
    },
    /// Two runs have one ID.
    #[error("task {task}: the run {run} appears twice")]
    DuplicateRun {
        /// The task.
        task: TaskId,
        /// The repeated ID.
        run: RunId,
    },
    /// The question rounds are not 1, 2, 3, … or an earlier one is still open.
    #[error("task {task}: the rounds of questions are out of order")]
    Questions {
        /// The task.
        task: TaskId,
        /// What is wrong.
        source: QuestionError,
    },
    /// The renewals do not fit the runs.
    #[error("task {task}: its renewals do not fit its runs")]
    Renewal {
        /// The task.
        task: TaskId,
        /// What is wrong.
        #[source]
        source: renewal::RenewalError,
    },
}

impl Member {
    /// When the task began to wait for its agent; `None` when it does not wait.
    #[must_use]
    pub const fn waiting_since(&self) -> Option<Timestamp> {
        self.waiting_since
    }

    /// Records that the task waits for its agent from `at`; a wait that began earlier keeps its moment.
    pub fn start_waiting(&mut self, at: Timestamp) -> Timestamp {
        *self.waiting_since.get_or_insert(at)
    }

    /// A member whose task is queued and has no runs yet, created by this version: it keeps a plan under step judging.
    #[must_use]
    pub fn new(task: TaskId, agent: Participant) -> Self {
        Self {
            task,
            agent,
            status: TaskStatus::Queued,
            idle: None,
            runs: Vec::new(),
            lead_worked_secs: 0,
            questions: Vec::new(),
            plan: Some(PlanKeeping::new()),
            plan_judging: true,
            refused_gate: Vec::new(),
            running_check: None,
            renewals: None,
            overdue_round: None,
            past_holders: Vec::new(),
            human_handovers: 0,
            waiting_since: None,
            holder_after_run: None,
            role: None,
            released_to_lead: None,
            coordinator_notified_tip: None,
        }
    }

    /// Attaches an explicit role to this member.
    #[must_use]
    pub const fn with_role(mut self, role: crate::kinds::Role) -> Self {
        self.role = Some(role);
        self
    }

    /// A member of a task created after plans (`0.35.0`) and before step judging (`#163`): it keeps a plan for
    /// structural plan faults, and its runs are never sent back for a step check mismatch.
    #[must_use]
    pub fn before_judging(task: TaskId, agent: Participant) -> Self {
        Self {
            task,
            agent,
            status: TaskStatus::Queued,
            idle: None,
            runs: Vec::new(),
            lead_worked_secs: 0,
            questions: Vec::new(),
            plan: Some(PlanKeeping::default()),
            plan_judging: false,
            refused_gate: Vec::new(),
            running_check: None,
            renewals: None,
            overdue_round: None,
            past_holders: Vec::new(),
            human_handovers: 0,
            waiting_since: None,
            holder_after_run: None,
            role: None,
            released_to_lead: None,
            coordinator_notified_tip: None,
        }
    }

    /// A member of a task created before this version kept plans: its runs are never sent back for a plan.
    #[must_use]
    pub const fn without_plan(task: TaskId, agent: Participant) -> Self {
        Self {
            task,
            agent,
            status: TaskStatus::Queued,
            idle: None,
            runs: Vec::new(),
            lead_worked_secs: 0,
            questions: Vec::new(),
            plan: None,
            plan_judging: false,
            refused_gate: Vec::new(),
            running_check: None,
            renewals: None,
            overdue_round: None,
            past_holders: Vec::new(),
            human_handovers: 0,
            waiting_since: None,
            holder_after_run: None,
            role: None,
            released_to_lead: None,
            coordinator_notified_tip: None,
        }
    }

    /// Synchronizes [`Self::plan_judging`] with [`PlanKeeping::judging`] after deserialization.
    fn sync_plan_judging(&mut self) {
        if let Some(plan) = &mut self.plan {
            let judging = self.plan_judging || plan.judging();
            plan.set_judging(judging);
            self.plan_judging = judging;
        } else {
            self.plan_judging = false;
        }
    }

    getter!("The task's ID.", pub const fn task(&self) -> &TaskId = &self.task);

    getter!("Who works in the task.", pub const fn agent(&self) -> &Participant = &self.agent);

    getter!(
        "The explicit role of the task, if set.",
        pub const fn role(&self) -> Option<crate::kinds::Role> = self.role
    );

    /// The questions the human was asked what becomes of the task after the last step of the ladder; `None` until then.
    #[must_use]
    pub fn asked_after_last_step(&self) -> Option<NonZeroU32> {
        self.renewals.as_ref().and_then(renewal::Renewals::asked)
    }

    /// The question the human is asked whether an overdue member gets one more session, while the member is stopped for
    /// it: the member's last question, answered or not. `None` for any other member.
    #[must_use]
    pub fn round_overdue_question(&self) -> Option<&Question> {
        if self.status() != TaskStatus::Stopped || self.idle() != Some(IdleCause::Stopped(StopCause::RoundOverdue)) {
            return None;
        }
        self.questions.last()
    }

    /// The question the human has to answer now: the open question of a member that waits for answers, or the open
    /// question whether an overdue member that is stopped for its round gets one more session.
    #[must_use]
    pub fn awaiting_answer(&self) -> Option<&Question> {
        match self.status() {
            TaskStatus::Questions => self.open_question(),
            TaskStatus::Queued
            | TaskStatus::Running
            | TaskStatus::Waiting
            | TaskStatus::Paused
            | TaskStatus::Stopped
            | TaskStatus::Failed
            | TaskStatus::Done => self.round_overdue_question().filter(|question| question.is_open()),
        }
    }

    /// Moves the overdue session of this member to the session it has now, begun at the time of its renewals: the round
    /// and the cut are kept, so that the briefing of that session still says the round is overdue. `false` for a member
    /// with no overdue session, or no renewals.
    pub(crate) fn renew_overdue_session(&mut self) -> bool {
        let (Some(renewals), Some(session)) = (self.renewals.as_ref(), self.overdue_round.as_ref()) else {
            return false;
        };
        let renewed = session.begun_again(renewals.at(), self.past_holders.len());
        self.overdue_round = Some(renewed);
        true
    }

    /// Whether the work of this member's task is owed to its team's lead, which is still to be told of it.
    #[must_use]
    pub fn owes_lead(&self) -> bool {
        self.renewals.as_ref().is_some_and(renewal::Renewals::lead_owed)
    }

    /// Whether the ladder gave the work of this member's task to its team's lead, also after the lead was told of it, and the
    /// task has begun no run since.
    #[must_use]
    pub fn given_to_lead(&self) -> bool {
        self.renewals
            .as_ref()
            .is_some_and(|renewals| renewals.given_to_lead(self.runs.len()))
    }

    /// Records that the harness closed this member as taken over by its lead at `at`.
    pub fn release_to_lead(&mut self, at: Timestamp) {
        self.released_to_lead = Some(at);
    }

    /// Whether the harness closed this member as taken over by its lead and it has begun no run since.
    #[must_use]
    pub const fn released_to_lead(&self) -> bool {
        self.released_to_lead.is_some()
    }

    /// The commit hash at which the coordinator was last told of unpublished work; `None` when it has not been told.
    #[must_use]
    pub fn coordinator_notified_tip(&self) -> Option<&CommitId> {
        self.coordinator_notified_tip.as_ref()
    }

    /// Records the commit at which the coordinator was told of unpublished work; `None` forgets it.
    pub fn set_coordinator_notified_tip(&mut self, tip: Option<CommitId>) {
        self.coordinator_notified_tip = tip;
    }

    /// Why the task is stopped or waiting; `None` otherwise or when no cause was recorded.
    #[must_use]
    pub const fn idle(&self) -> Option<IdleCause> {
        self.idle
    }

    /// Records why the task is stopped or waiting; `None` clears it.
    pub const fn set_idle(&mut self, cause: Option<IdleCause>) {
        self.idle = cause;
    }

    /// Whether the team is still owed notice of this task's busy hand-over.
    #[must_use]
    pub fn busy_notice_owed(&self) -> bool {
        self.renewals.as_ref().is_some_and(renewal::Renewals::busy_notice_owed)
    }

    /// The original holder, retained for the task's Git branch and legacy bus membership recovery.
    /// Bus messages and run identities use the current holder returned by [`Self::agent`].
    #[must_use]
    pub fn bus_agent(&self) -> &Participant {
        self.past_holders.first().map_or(&self.agent, |first| &first.agent)
    }

    getter!("Where the task is in its life.", pub const fn status(&self) -> TaskStatus = self.status);

    /// Completed run seconds worked since the current holder took the task.
    #[must_use]
    pub const fn lead_worked_secs(&self) -> u64 {
        self.lead_worked_secs
    }

    getter!("The runs, oldest first.", pub fn runs(&self) -> &[Run] = &self.runs);

    getter!(
        "The agents that held the task before the one that holds it now, oldest first.",
        pub fn past_holders(&self) -> &[holding::Holding] = &self.past_holders
    );

    /// Hand-overs selected by the harness, excluding those selected by the human.
    #[must_use]
    pub fn harness_takeovers(&self) -> usize {
        self.past_holders.len().saturating_sub(self.human_handovers)
    }

    /// Hand-overs the harness selected whose `until` is not before `at`.
    ///
    /// A holding written before `by_human` existed carries no mark, so an unmarked holding may be a human swap. The
    /// human hand-overs that no mark accounts for (`human_handovers` less the marked holdings) are taken out of the
    /// unmarked ones of the window first; the count is then the least it can be, so a legacy human swap inside the
    /// window is never counted as a harness takeover, at the cost of missing a harness takeover that shares the window
    /// with one. Holdings written with the mark are exact.
    #[must_use]
    pub fn harness_takeovers_since(&self, at: Timestamp) -> usize {
        let marked_humans = self.past_holders.iter().filter(|holding| holding.by_human).count();
        let unknown_humans = self.human_handovers.saturating_sub(marked_humans);
        let unmarked_in_window = self
            .past_holders
            .iter()
            .filter(|holding| !holding.by_human && holding.until >= at)
            .count();
        unmarked_in_window.saturating_sub(unknown_humans)
    }

    getter!(
        "How many times the task was started in a new session again; `None` until it was.",
        pub const fn renewals(&self) -> Option<&renewal::Renewals> = self.renewals.as_ref()
    );

    getter!("The questions asked, oldest first.", pub fn questions(&self) -> &[Question] = &self.questions);

    getter!("The run that is going, if one is.", pub fn current_run(&self) -> Option<&Run> = self.runs.last().filter(|run| run.is_running()));

    getter!(
        "The questions that wait for the human, if there are any.",
        pub fn open_question(&self) -> Option<&Question> = self.questions.last().filter(|question| question.is_open())
    );

    getter!(
        "The session of the latest run since the task was last started anew that has one: the one a new run resumes. \
         No session of a run before that renewal is resumed.",
        pub fn last_session(&self) -> Option<&SessionId> = self.session_runs()
        .iter()
        .rev()
        .find_map(Run::session)
    );

    getter!(
        "What the task keeps of its plan; `None` for a task created before plans.",
        pub const fn plan(&self) -> Option<&PlanKeeping> = self.plan.as_ref()
    );

    /// Counts a send-back of the task for its plan, which its next run delivers with `reason`; nothing for a task
    /// created before plans.
    pub fn send_back(&mut self, reason: PlanReason) {
        if let Some(keeping) = &mut self.plan {
            keeping.send_back(reason);
        }
    }

    /// Keeps `titles` as the titles of the steps the send-back or question about the plan being made found lost;
    /// nothing for a task created before plans.
    pub fn keep_lost_titles(&mut self, titles: Vec<LostTitle>) {
        if let Some(keeping) = &mut self.plan {
            keeping.keep_lost_titles(titles);
        }
    }

    /// Records that the human was asked about the task's plan in questions `question`; nothing for a task created
    /// before plans.
    pub fn plan_asked(&mut self, question: NonZeroU32) {
        if let Some(keeping) = &mut self.plan {
            keeping.asked(question);
        }
    }

    /// Counts one send-back the human granted beyond `[plan] bounces`; nothing for a task created before plans.
    pub fn grant_another_send_back(&mut self) {
        if let Some(keeping) = &mut self.plan {
            keeping.grant_another();
        }
    }

    /// The reason of the send-back that waits for the next run, taken out: the run that starts is told it, and no later
    /// run is. `None` when nothing waits, and for a task created before plans.
    pub fn take_plan_reason(&mut self) -> Option<PlanReason> {
        self.plan.as_mut().and_then(PlanKeeping::take_pending)
    }

    /// Adds a refused gate command check notice on the member's plan keeping, or on the member itself for a legacy task.
    pub fn add_plan_refused_gate(&mut self, step: ItemId, command: String) {
        if let Some(keeping) = &mut self.plan {
            keeping.add_refused_gate(step, command);
        } else if !self.refused_gate.iter().any(|(s, c)| *s == step && *c == command) {
            self.refused_gate.push((step, command));
        }
    }

    /// The refused gate command notices waiting for the next run, if any.
    #[must_use]
    pub fn plan_refused_gate(&self) -> &[(ItemId, String)] {
        if let Some(keeping) = &self.plan
            && !keeping.refused_gate().is_empty()
        {
            return keeping.refused_gate();
        }
        &self.refused_gate
    }

    /// Takes the refused gate command notices from the member's plan keeping, clearing them for future runs.
    pub fn take_plan_refused_gate(&mut self) -> Vec<(ItemId, String)> {
        let mut taken = self.plan.as_mut().map_or_else(Vec::new, PlanKeeping::take_refused_gate);
        for (step, command) in std::mem::take(&mut self.refused_gate) {
            if !taken.iter().any(|(s, c)| *s == step && *c == command) {
                taken.push((step, command));
            }
        }
        taken
    }

    /// The human said to send the run back once more: one more send-back is granted and counted, and the plan's
    /// stage is open again, so that a run that still ends against the plan asks the human anew; nothing for a task
    /// created before plans.
    pub fn send_back_once_more(&mut self) {
        if let Some(keeping) = &mut self.plan {
            keeping.once_more();
        }
    }

    /// The human answered questions `question` about the task's plan: the next run is to be given the answers, which
    /// no run asked for; nothing for a task created before plans.
    pub fn plan_answered(&mut self, question: NonZeroU32) {
        if let Some(keeping) = &mut self.plan {
            keeping.answered(question);
        }
    }

    /// The questions about the plan whose answers no run has been given yet, taken out: the run that starts is given
    /// them, and no later run is.
    pub fn take_unread_plan_answers(&mut self) -> Option<NonZeroU32> {
        self.plan.as_mut().and_then(PlanKeeping::take_unread_answers)
    }

    /// The human said to go on as it is: no run of the task is sent back for its plan again.
    pub fn release_plan(&mut self) {
        if let Some(keeping) = &mut self.plan {
            keeping.release();
        }
    }

    /// The task starts another item than its last run worked on: its plan keeping starts again, as a first run's does.
    /// Nothing for a task created before plans.
    pub fn close_plan_for_next_item(&mut self) {
        if let Some(keeping) = &mut self.plan {
            keeping.close_for_next_item();
        }
    }

    /// The plan of the task's last run was accepted at `DONE`: the next send-back starts a new count; nothing for a
    /// task created before plans.
    pub fn accept_plan(&mut self) {
        if let Some(keeping) = &mut self.plan {
            keeping.accept();
        }
    }

    /// The finished run whose command checks or plan settlement are in progress, when one is.
    #[must_use]
    pub fn plan_running_check(&self) -> Option<&RunningPlanCheck> {
        self.running_check
            .as_ref()
            .or_else(|| self.plan.as_ref().and_then(PlanKeeping::running_check))
    }

    /// Sets or clears the record of a finished run whose command checks or plan settlement are in progress.
    pub fn set_plan_running_check(&mut self, check: Option<RunningPlanCheck>) {
        self.running_check = check;
        if let Some(keeping) = &mut self.plan {
            keeping.set_running_check(None);
        }
    }

    /// Changes the task's status.
    ///
    /// # Errors
    /// [`InvalidTransition`] when the status's table does not allow the change.
    pub fn transition(&mut self, next: TaskStatus) -> Result<(), InvalidTransition<TaskStatus>> {
        self.status = self.status.transition_to(next)?;
        // Every allowed transition ends the current queued wait; resuming starts a fresh interval.
        self.waiting_since = None;
        match next {
            TaskStatus::Stopped | TaskStatus::Waiting => {}
            TaskStatus::Queued
            | TaskStatus::Running
            | TaskStatus::Questions
            | TaskStatus::Paused
            | TaskStatus::Failed
            | TaskStatus::Done => {
                self.idle = None;
            }
        }
        Ok(())
    }

    /// Moves a task to [`TaskStatus::Failed`] after a daemon Git boundary refusal, without requiring a current run or
    /// loosening ordinary status transitions. Returns `true` when the status changed and `false` if already failed.
    pub fn fail_git_boundary(&mut self) -> bool {
        if self.status == TaskStatus::Failed {
            return false;
        }
        self.status = TaskStatus::Failed;
        self.waiting_since = None;
        self.idle = None;
        true
    }

    /// Records that the task is started anew, in a new session, after `trouble` made the runs of the session it had go
    /// bad: the runs before the new one are not counted or resumed any more, and the new session's run starts in no
    /// session. A task with no run to have gone bad is not started anew. Only [`State::renew_task`](super::State::renew_task)
    /// calls it, after it refused the roles that are never started anew (a worker, a reviewer).
    ///
    /// Returns whether the task was started anew: `false` when nothing changed.
    ///
    /// # Errors
    /// [`NotAfterTheLastRun`](super::RenewalError::NotAfterTheLastRun) when no run of the task started before `at`.
    pub(crate) fn renew(&mut self, trouble: ladder::Trouble, at: Timestamp) -> Result<bool, renewal::RenewalError> {
        self.begin_session(trouble, at, SessionStart::Renewal)
    }

    /// Records the size in tokens that ended the session of the renewal, when there is one.
    pub(crate) fn keep_context_tokens(&mut self, tokens: u64) {
        if let Some(renewals) = self.renewals.as_mut() {
            renewals.keep_context_tokens(tokens);
        }
    }

    /// Records that the agent that holds the task now begins its own session, after `trouble` made the runs of the
    /// agent before it go bad: like [`Member::renew`], but no new session of the task's agent is counted. Only
    /// [`State::begin_holder_session`](super::State::begin_holder_session) calls it.
    ///
    /// # Errors
    /// [`NotAfterTheLastRun`](super::RenewalError::NotAfterTheLastRun) when no run of the task started before `at`.
    pub(crate) fn begin_holder_session(
        &mut self,
        trouble: ladder::Trouble,
        at: Timestamp,
    ) -> Result<bool, renewal::RenewalError> {
        self.begin_session(trouble, at, SessionStart::HandOver)
    }

    /// Records that the human is asked, in questions `question`, what becomes of the task after `trouble` at its last
    /// step, at `at`: a session begins as for a hand-over, so that no session of the runs before is resumed whatever the
    /// answer. Only [`State::ask_after_last_step`](super::State::ask_after_last_step) calls it. Returns `false` for a
    /// task with no run, which records nothing.
    ///
    /// # Errors
    /// [`NotAfterTheLastRun`](super::RenewalError::NotAfterTheLastRun) when no run of the task started before `at`.
    pub(crate) fn ask_after_last_step(
        &mut self,
        trouble: ladder::Trouble,
        question: NonZeroU32,
        at: Timestamp,
    ) -> Result<bool, renewal::RenewalError> {
        let begun = self.begin_session(trouble, at, SessionStart::HandOver)?;
        if let Some(renewals) = self.renewals.as_mut().filter(|_| begun) {
            renewals.ask(question);
        }
        Ok(begun)
    }

    /// Records that the work of the task, whose runs went bad with `trouble`, is owed to its team's lead from `at`, with a
    /// session boundary as for a hand-over; `false` for a task with no run, which records nothing. Only
    /// [`State::owe_lead`](super::State::owe_lead) calls it.
    ///
    /// # Errors
    /// [`NotAfterTheLastRun`](super::RenewalError::NotAfterTheLastRun) when no run of the task started before `at`.
    pub(crate) fn owe_lead(&mut self, trouble: ladder::Trouble, at: Timestamp) -> Result<bool, renewal::RenewalError> {
        let begun = self.begin_session(trouble, at, SessionStart::HandOver)?;
        if let Some(renewals) = self.renewals.as_mut().filter(|_| begun) {
            renewals.owe_lead(Some(at));
        }
        Ok(begun)
    }

    /// Records that the task's lead was told of its work: nothing is owed any more.
    pub(crate) fn lead_told(&mut self) {
        if let Some(renewals) = self.renewals.as_mut() {
            renewals.owe_lead(None);
        }
    }

    /// Keeps or clears the team-message obligation of a busy hand-over.
    pub(crate) fn owe_busy_notice(&mut self, owed: bool) {
        if let Some(renewals) = self.renewals.as_mut() {
            renewals.owe_busy_notice(owed);
        }
    }

    /// Records the overdue session of the task, cut at `minutes` against `limit`, begun at the time of its renewals;
    /// `false` for a task with no renewals, which records nothing.
    pub(crate) fn record_overdue_round(&mut self, round: RoundId, cut: RoundCut) -> bool {
        let Some(renewals) = self.renewals.as_ref() else {
            return false;
        };
        let holders = self.past_holders.len();
        self.overdue_round = Some(renewal::OverdueRound::new(round, cut, renewals.at(), holders));
        true
    }

    /// The round of the overdue session of the task, when the session began for an overdue round.
    #[must_use]
    pub fn overdue_round(&self) -> Option<&RoundId> {
        self.overdue_round.as_ref().map(renewal::OverdueRound::round)
    }

    /// The overdue session of the task while it is the session that began it: `None` once another session began.
    #[must_use]
    pub fn overdue_session(&self) -> Option<&renewal::OverdueRound> {
        let session = self.overdue_round.as_ref()?;
        let renewals = self.renewals.as_ref()?;
        // A session begun at the same second as the cut is still another one when a holder changed after the cut.
        let same_holders = self.past_holders.len() == session.holders();
        (renewals.at() == session.at() && same_holders).then_some(session)
    }

    /// Records the start of a new session, by `start`, after `trouble`, at `at`; `false` for a task with no run.
    fn begin_session(
        &mut self,
        trouble: ladder::Trouble,
        at: Timestamp,
        start: SessionStart,
    ) -> Result<bool, renewal::RenewalError> {
        let after_runs = self.runs.len();
        match self.runs.last() {
            Some(last) => {
                if last.started_at().as_utc() > at.as_utc() {
                    return Err(renewal::RenewalError::NotAfterTheLastRun {
                        at,
                        started_at: last.started_at(),
                    });
                }
            }
            // A task that never ran has no session to end. A busy agent's hand-over still briefs its new holder on it,
            // so the boundary is recorded with no run before it; any other task records nothing, as before.
            None if start == SessionStart::HandOver && trouble == ladder::Trouble::Busy => {}
            None => return Ok(false),
        }
        match (&mut self.renewals, start) {
            (Some(renewals), SessionStart::Renewal) => renewals.record(at, trouble, after_runs),
            (Some(renewals), SessionStart::HandOver) => renewals.hand_over(at, trouble, after_runs),
            (None, SessionStart::Renewal) => self.renewals = Some(renewal::Renewals::first(at, trouble, after_runs)),
            (None, SessionStart::HandOver) => {
                self.renewals = Some(renewal::Renewals::handed_over(at, trouble, after_runs));
            }
        }
        Ok(true)
    }

    /// Gives the task to `holder` at `at`, keeping the agent that held it as one of its past and no longer its own. Only
    /// [`State::hand_over_task`](super::State::hand_over_task) calls it, after it checked the hand-over against the team.
    pub(crate) fn held_task(&mut self, holder: Participant, at: Timestamp) {
        self.waiting_since = None;
        self.lead_worked_secs = 0;
        self.holder_after_run = self.runs.last().map(|run| run.id().clone());
        self.lead_told();
        let before = std::mem::replace(&mut self.agent, holder);
        self.past_holders.push(holding::Holding {
            agent: before,
            until: at,
            by_human: false,
        });
    }

    /// Excludes a human-selected hand-over from the harness replacement allowance.
    pub(crate) fn record_human_handover(&mut self) {
        // Called right after `held_task`, so the last holding is the human's hand-over.
        if let Some(holding) = self.past_holders.last_mut() {
            holding.by_human = true;
        }
        self.human_handovers = self.human_handovers.saturating_add(1);
    }

    /// Records that a run has started.
    ///
    /// # Errors
    /// [`RunError::AlreadyRunning`] when a run is going; [`RunError::DuplicateRun`] when the task has a run with
    /// this ID.
    pub fn begin_run(&mut self, id: RunId, at: Timestamp, session: Option<SessionId>) -> Result<(), RunError> {
        self.begin_run_for(id, at, session, Vec::new())
    }

    /// Records that a run has started that works for `rounds`; whether they are rounds of the team is for the caller to
    /// have checked.
    ///
    /// # Errors
    /// As [`Member::begin_run`]; [`RunError::RoundTwice`] when `rounds` names a round twice.
    pub(super) fn begin_run_for(
        &mut self,
        id: RunId,
        at: Timestamp,
        session: Option<SessionId>,
        rounds: Vec<RoundId>,
    ) -> Result<(), RunError> {
        if let Some(run) = self.current_run() {
            return Err(RunError::AlreadyRunning { run: run.id().clone() });
        }
        if self.runs.iter().any(|run| run.id() == &id) {
            return Err(RunError::DuplicateRun { run: id });
        }
        // The run is built first: a run that cannot begin leaves the member as it was.
        let run = Run::started_for(id, at, session, rounds)?;
        self.waiting_since = None;
        self.released_to_lead = None;
        let first = self.runs.is_empty();
        self.runs.push(run);
        // The first run of a task is the one whose prompt numbers the requirements of its item: a task whose first run
        // started before keeps its plan as it is, and is sent back for the requirements only once its plan names one.
        if let Some(plan) = self.plan.as_mut().filter(|_| first) {
            plan.tie_requirements();
        }
        Ok(())
    }

    /// Records the session the CLI reported for the run that is going.
    ///
    /// # Errors
    /// [`RunError::NotRunning`] when no run is going.
    pub fn attach_session(&mut self, session: SessionId) -> Result<(), RunError> {
        self.current_run_mut()?.attach_session(session);
        Ok(())
    }

    /// Forgets the session of the current run: a run stopped before its CLI started a session keeps no session behind.
    /// An earlier run's session is not cleared; [`last_session`](Member::last_session) still finds it.
    ///
    /// # Errors
    /// [`RunError::NotRunning`] when no run is going.
    pub fn forget_unnamed_session(&mut self) -> Result<(), RunError> {
        self.current_run_mut()?.forget_session();
        Ok(())
    }

    /// Records whether the run that is going called a tool step.
    ///
    /// # Errors
    /// [`RunError::NotRunning`] when no run is going.
    pub fn note_used_tool(&mut self, used_tool: bool) -> Result<(), RunError> {
        self.current_run_mut()?.note_used_tool(used_tool);
        Ok(())
    }

    /// Records how the run that is going ended.
    ///
    /// # Errors
    /// [`RunError::NotRunning`] when no run is going; [`RunError::EndsBeforeStart`] when `at` is before the run
    /// started.
    pub fn end_run(&mut self, at: Timestamp, end: RunEnd) -> Result<(), RunError> {
        let run = self.current_run_mut()?;
        let started_at = run.started_at();
        run.end(at, end)?;
        let seconds = (at.as_utc() - started_at.as_utc()).whole_seconds().unsigned_abs();
        self.lead_worked_secs = self.lead_worked_secs.saturating_add(seconds);
        Ok(())
    }

    /// The runs of the session the task is in: those since it was last started anew, or all of them.
    #[must_use]
    pub fn session_runs(&self) -> &[Run] {
        let runs = renewal::runs_since(&self.runs, self.renewals.as_ref());
        let Some(boundary) = &self.holder_after_run else {
            return runs;
        };
        let mut remaining = runs;
        while let Some((run, rest)) = remaining.split_first() {
            if run.id() == boundary {
                return rest;
            }
            remaining = rest;
        }
        // A later renewal may already have excluded the previous holder's last run.
        runs
    }

    /// Whether the last run opened the session it is in: the first run of the session, or the first run ever of the
    /// task. A run that used a new session is a fresh start — the retries before it do not apply to it. The session a
    /// run is in follows the identity the CLI reports, not the count since the last renewal: a run whose CLI named a
    /// session different from the one before it opened its own session, even when the task has runs since the last
    /// renewal (a CLI change).
    #[must_use]
    pub fn first_of_session(&self) -> bool {
        self.runs.len() == 1 || self.session_runs().len() == 1 || self.opened_a_new_session()
    }

    /// Whether the last run named a session different from the one before it. A last run that named no session does
    /// not count: without a reported identity there is no evidence that the CLI opened a different session.
    fn opened_a_new_session(&self) -> bool {
        let Some(last) = self.runs.last().and_then(Run::session) else {
            return false;
        };
        let Some(previous) = self
            .runs
            .len()
            .checked_sub(2)
            .and_then(|index| self.runs.get(index))
            .and_then(Run::session)
        else {
            return false;
        };
        last != previous
    }

    /// Whether the task was started anew and the run of its new session has not begun: that run is briefed. Every run
    /// since the renewal is void — ended `Stopped` or `NoStatus` with no exit code, no session, no tool call — so a renewal
    /// is not used up.
    #[must_use]
    pub fn awaits_new_session(&self) -> bool {
        let Some(renewals) = self.renewals.as_ref() else {
            return false;
        };
        if renewals.awaits_run(self.runs.len()) {
            return true;
        }
        // Every run since the renewal that had substance (not void) consumes it; all-void keeps it.
        let since = renewal::runs_since(&self.runs, Some(renewals));
        !since.is_empty() && since.iter().all(Run::is_void)
    }

    /// Whether the last run is the immediate run of the last renewal: the only run since the task was last started
    /// anew. It is the run the one retry of a no-tool renewal applies to; a later run of the same or of a later
    /// session is a fresh start, not the run the renewal was recorded for.
    #[must_use]
    pub fn is_the_renewed_run(&self) -> bool {
        self.renewals
            .as_ref()
            .is_some_and(|renewals| renewal::runs_since(&self.runs, Some(renewals)).len() == 1)
    }

    /// How many of the latest runs went bad in a row since the task was started anew.
    #[must_use]
    pub fn bad_runs_since_renewal(&self) -> u32 {
        let Some(end) = self.session_runs().last().and_then(|run| match run.state() {
            RunState::Ended { end, .. } => Some(end),
            RunState::Running => None,
        }) else {
            return 0;
        };
        renewal::trouble_of(end).map_or(0, |trouble| {
            renewal::bad_runs_in_a_row(self.session_runs(), None, trouble)
        })
    }

    /// The run that is going, to change it.
    fn current_run_mut(&mut self) -> Result<&mut Run, RunError> {
        self.runs
            .last_mut()
            .filter(|run| run.is_running())
            .ok_or(RunError::NotRunning)
    }

    /// Records that questions were put to the human.
    ///
    /// # Errors
    /// [`QuestionError::StillOpen`] when the last questions are open; [`QuestionError::WrongNumber`] when the number is
    /// not the next one; [`QuestionError::NumbersExhausted`] when the last number is the largest there is.
    pub fn ask_question(&mut self, question: Question) -> Result<(), QuestionError> {
        check_next_question(self.questions.last(), &question)?;
        self.questions.push(question);
        Ok(())
    }

    /// Points the questions `number` at `file`, where the daemon moved their file; see [`Question::relocate`].
    ///
    /// # Errors
    /// [`QuestionError::NoSuchQuestions`] when the task asked no questions with `number`.
    pub fn relocate_question(&mut self, number: NonZeroU32, file: AbsolutePath) -> Result<(), QuestionError> {
        let question = self
            .questions
            .iter_mut()
            .find(|question| question.number() == number)
            .ok_or(QuestionError::NoSuchQuestions { number })?;
        question.relocate(file);
        Ok(())
    }

    /// Records the answer to questions, given by `by` (`None` is the human).
    ///
    /// # Errors
    /// [`QuestionError::NoSuchQuestions`], [`QuestionError::AlreadyAnswered`], or
    /// [`QuestionError::AnswerBeforeQuestion`].
    pub fn answer_question(
        &mut self,
        number: NonZeroU32,
        at: Timestamp,
        via: AnsweredVia,
        by: Option<DecidedBy>,
    ) -> Result<(), QuestionError> {
        let question = self
            .questions
            .iter_mut()
            .find(|question| question.number() == number)
            .ok_or(QuestionError::NoSuchQuestions { number })?;
        if !question.is_open() {
            return Err(QuestionError::AlreadyAnswered { number });
        }
        question.answer(at, via, by)?;
        Ok(())
    }
}

/// Checks that `question` may follow `last`, the latest questions so far: they are answered and `question` has the next
/// number.
fn check_next_question(last: Option<&Question>, question: &Question) -> Result<(), QuestionError> {
    if let Some(open) = last.filter(|last| last.is_open()) {
        return Err(QuestionError::StillOpen { number: open.number() });
    }
    let expected = match last {
        None => NonZeroU32::MIN,
        Some(last) => last
            .number()
            .checked_add(1)
            .ok_or(QuestionError::NumbersExhausted { last: last.number() })?,
    };
    if question.number() != expected {
        return Err(QuestionError::WrongNumber {
            expected,
            got: question.number(),
        });
    }
    Ok(())
}

/// Checks the order of the runs of task `task`: no ID twice, and only the last may be going.
fn check_runs(task: &TaskId, runs: &[Run]) -> Result<(), MemberError> {
    let mut seen = HashSet::new();
    for (index, run) in runs.iter().enumerate() {
        if !seen.insert(run.id()) {
            return Err(MemberError::DuplicateRun {
                task: task.clone(),
                run: run.id().clone(),
            });
        }
        if run.is_running() && index + 1 != runs.len() {
            return Err(MemberError::RunningNotLast {
                task: task.clone(),
                run: run.id().clone(),
            });
        }
    }
    Ok(())
}

/// Checks the questions of task `task`: they are numbered 1, 2, 3, … and only the last may be open.
fn check_questions(task: &TaskId, questions: &[Question]) -> Result<(), MemberError> {
    let mut previous: Option<&Question> = None;
    for question in questions {
        check_next_question(previous, question).map_err(|source| MemberError::Questions {
            task: task.clone(),
            source,
        })?;
        previous = Some(question);
    }
    Ok(())
}

/// Checks the run, question and renewal invariants of a complete member.
fn check_member(member: &Member) -> Result<(), MemberError> {
    if member.human_handovers > member.past_holders.len() {
        return Err(MemberError::HumanHandovers {
            task: member.task.clone(),
            handovers: member.human_handovers,
            holders: member.past_holders.len(),
        });
    }
    check_runs(&member.task, &member.runs)?;
    check_questions(&member.task, &member.questions)?;
    if let Some(renewals) = &member.renewals {
        renewal::check_renewals(renewals, &member.runs).map_err(|source| MemberError::Renewal {
            task: member.task.clone(),
            source,
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::kinds::tests::assert_keywords;
    use crate::state::fixtures::{assert_refused, at, inv, item, member, normal, nz, path, run, task, worker};
    use crate::state::{PlanStage, QuestionState};
    use crate::status::RunOutcome;

    /// A member's serialized shape, used to construct states that the public constructors refuse.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct MemberWire {
        /// See [`Member`].
        task: TaskId,
        /// See [`Member`].
        agent: Participant,
        /// See [`Member`].
        status: TaskStatus,
        /// Completed run seconds in the persisted member shape.
        #[serde(default)]
        lead_worked_secs: u64,
        /// Human-selected hand-overs in the persisted member shape.
        #[serde(default)]
        human_handovers: usize,
        /// See [`Member`].
        #[serde(default)]
        runs: Vec<Run>,
        /// See [`Member`].
        #[serde(default)]
        questions: Vec<Question>,
        /// See [`Member`].
        #[serde(default)]
        plan: Option<PlanKeeping>,
        /// See [`Member`].
        #[serde(default)]
        plan_judging: bool,
        /// See [`Member`].
        #[serde(default)]
        refused_gate: Vec<(ItemId, String)>,
        /// See [`Member`].
        #[serde(default)]
        running_check: Option<RunningPlanCheck>,
    }

    impl TryFrom<MemberWire> for Member {
        type Error = MemberError;

        fn try_from(wire: MemberWire) -> Result<Self, Self::Error> {
            let mut member = Self {
                task: wire.task,
                agent: wire.agent,
                status: wire.status,
                runs: wire.runs,
                lead_worked_secs: wire.lead_worked_secs,
                questions: wire.questions,
                plan: wire.plan,
                plan_judging: wire.plan_judging,
                refused_gate: wire.refused_gate,
                running_check: wire.running_check,
                renewals: None,
                overdue_round: None,
                past_holders: Vec::new(),
                human_handovers: wire.human_handovers,
                waiting_since: None,
                holder_after_run: None,
                role: None,
                released_to_lead: None,
                coordinator_notified_tip: None,
                idle: None,
            };
            member.sync_plan_judging();
            check_member(&member)?;
            Ok(member)
        }
    }

    /// A queued member of task 1: `codex-1`.
    fn codex() -> Member {
        member(1, normal("codex-1"))
    }

    /// Questions number `number` asked at `seconds`.
    fn asked(number: u32, seconds: u32) -> Question {
        Question::new(
            nz(number),
            path(&format!("/home/u/tasks/task-1/questions-{number}.md")),
            at(seconds),
        )
    }

    // ---- participants -------------------------------------------------------------------------------------------

    #[test]
    fn a_participant_has_its_tier_and_name() {
        assert_eq!(
            (normal("codex-1").tier(), normal("codex-1").name()),
            (Tier::Normal, "codex-1")
        );
        assert_eq!(
            (worker("worker-1").tier(), worker("worker-1").name()),
            (Tier::Worker, "worker-1")
        );
        assert_eq!(
            (inv("inv-opus").tier(), inv("inv-opus").name()),
            (Tier::Investigator, "inv-opus")
        );
    }

    #[test]
    fn a_participant_is_written_with_its_tier_and_name_and_reads_back() {
        for (participant, expected) in [
            (normal("codex-1"), json!({"tier": "normal", "name": "codex-1"})),
            (worker("worker-1"), json!({"tier": "worker", "name": "worker-1"})),
            (inv("inv-opus"), json!({"tier": "investigator", "name": "inv-opus"})),
        ] {
            let value = serde_json::to_value(&participant).unwrap();

            assert_eq!(value, expected);
            assert_eq!(serde_json::from_value::<Participant>(value).unwrap(), participant);
        }
    }

    #[test]
    fn the_tiers_of_participants_are_written_like_the_tiers_of_the_configuration() {
        let texts: Vec<(Tier, &str)> = Tier::ALL.iter().map(|&tier| (tier, tier.as_str())).collect();
        assert_keywords(&texts);
        for participant in [normal("a"), worker("b"), inv("c")] {
            let value = serde_json::to_value(&participant).unwrap();

            assert_eq!(value["tier"], json!(participant.tier().as_str()));
        }
    }

    #[test]
    fn a_participant_with_an_unknown_tier_or_a_bad_name_is_refused() {
        for value in [
            json!({"tier": "lead", "name": "codex-1"}),
            json!({"tier": "normal", "name": "Codex 1"}),
            json!({"tier": "normal", "name": ""}),
            json!({"tier": "normal"}),
            json!({"name": "codex-1"}),
        ] {
            assert_refused::<Participant>(&value.clone());
        }
    }

    // ---- the status ---------------------------------------------------------------------------------------------

    #[test]
    fn a_new_member_is_queued_with_no_runs_and_no_questions() {
        let member = codex();

        assert_eq!(
            (member.task(), member.agent(), member.status()),
            (&task(1), &normal("codex-1"), TaskStatus::Queued)
        );
        assert!(member.runs().is_empty() && member.questions().is_empty());
        assert!(member.current_run().is_none() && member.open_question().is_none() && member.last_session().is_none());
    }

    #[test]
    fn the_status_follows_the_table_of_task_statuses() {
        let mut member = codex();

        for next in [
            TaskStatus::Running,
            TaskStatus::Questions,
            TaskStatus::Queued,
            TaskStatus::Running,
            TaskStatus::Done,
        ] {
            member.transition(next).unwrap();

            assert_eq!(member.status(), next);
        }
    }

    #[test]
    fn a_status_change_the_table_does_not_allow_is_refused_and_changes_nothing() {
        let mut member = codex();

        let err = member.transition(TaskStatus::Done).unwrap_err();

        assert_eq!(
            err,
            InvalidTransition {
                from: TaskStatus::Queued,
                to: TaskStatus::Done
            }
        );
        assert_eq!(member.status(), TaskStatus::Queued);
        assert_eq!(
            member.transition(TaskStatus::Queued).unwrap_err().to,
            TaskStatus::Queued
        );
    }

    // ---- runs ---------------------------------------------------------------------------------------------------

    #[test]
    fn a_run_is_begun_and_is_the_current_one_until_it_ends() {
        let mut member = codex();

        member.begin_run(run(1), at(5), None).unwrap();

        assert_eq!(member.runs().len(), 1);
        assert_eq!(member.current_run().map(Run::id), Some(&run(1)));
        member
            .end_run(
                at(9),
                RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
            )
            .unwrap();
        assert!(member.current_run().is_none());
        assert_eq!(member.runs().len(), 1);
    }

    #[test]
    fn only_one_run_goes_at_a_time() {
        let mut member = codex();
        member.begin_run(run(1), at(5), None).unwrap();

        let err = member.begin_run(run(2), at(6), None).unwrap_err();

        assert_eq!(err, RunError::AlreadyRunning { run: run(1) });
        assert_eq!(member.runs().len(), 1);
    }

    #[test]
    fn a_run_id_is_not_used_twice() {
        let mut member = codex();
        member.begin_run(run(1), at(5), None).unwrap();
        member.end_run(at(6), RunEnd::Hung).unwrap();

        let err = member.begin_run(run(1), at(7), None).unwrap_err();

        assert_eq!(err, RunError::DuplicateRun { run: run(1) });
        member.begin_run(run(2), at(7), None).unwrap();
        assert_eq!(member.runs().len(), 2);
    }

    #[test]
    fn ending_needs_a_run_that_goes_and_a_time_not_before_its_start() {
        let mut member = codex();
        assert_eq!(member.end_run(at(1), RunEnd::Stopped), Err(RunError::NotRunning));
        member.begin_run(run(1), at(5), None).unwrap();

        let err = member.end_run(at(4), RunEnd::Stopped).unwrap_err();

        assert_eq!(
            err,
            RunError::EndsBeforeStart {
                run: run(1),
                started_at: at(5),
                at: at(4)
            }
        );
        assert!(member.current_run().is_some());
        member.end_run(at(5), RunEnd::Stopped).unwrap();
        assert_eq!(member.end_run(at(6), RunEnd::Stopped), Err(RunError::NotRunning));
    }

    #[test]
    fn the_session_of_the_latest_run_that_has_one_is_the_one_to_resume() {
        let mut member = codex();
        member.begin_run(run(1), at(5), None).unwrap();
        assert_eq!(member.attach_session("ses-1".parse().unwrap()), Ok(()));
        member.end_run(at(6), RunEnd::Hung).unwrap();
        member.begin_run(run(2), at(7), None).unwrap();
        assert_eq!(member.last_session().map(SessionId::as_str), Some("ses-1"));

        member.attach_session("ses-2".parse().unwrap()).unwrap();

        assert_eq!(member.last_session().map(SessionId::as_str), Some("ses-2"));
        member.end_run(at(8), RunEnd::Hung).unwrap();
        member.begin_run(run(3), at(9), Some("ses-3".parse().unwrap())).unwrap();
        assert_eq!(member.last_session().map(SessionId::as_str), Some("ses-3"));
    }

    #[test]
    fn a_session_cannot_be_attached_when_no_run_goes() {
        let mut member = codex();
        assert_eq!(
            member.attach_session("ses-1".parse().unwrap()),
            Err(RunError::NotRunning)
        );
        member.begin_run(run(1), at(5), None).unwrap();
        member.end_run(at(6), RunEnd::Hung).unwrap();

        assert_eq!(
            member.attach_session("ses-1".parse().unwrap()),
            Err(RunError::NotRunning)
        );
        assert!(member.last_session().is_none());
    }

    #[test]
    fn a_run_stopped_before_its_cli_started_a_session_forgets_the_daemon_named_session() {
        let mut member = codex();
        member
            .begin_run(run(1), at(5), Some("ses-daemon".parse().unwrap()))
            .unwrap();
        assert_eq!(member.runs()[0].session().map(SessionId::as_str), Some("ses-daemon"));

        member.forget_unnamed_session().unwrap();

        assert_eq!(member.runs()[0].session(), None);

        // last_session still finds a session from an earlier run.
        member.end_run(at(6), RunEnd::Stopped).unwrap();
        member
            .begin_run(run(2), at(7), Some("ses-real".parse().unwrap()))
            .unwrap();
        member.attach_session("ses-real".parse().unwrap()).unwrap();
        member.end_run(at(8), RunEnd::Stopped).unwrap();
        assert_eq!(member.last_session().map(SessionId::as_str), Some("ses-real"));
    }

    #[test]
    fn forgetting_a_session_keeps_the_session_of_an_earlier_run() {
        let mut member = codex();
        member
            .begin_run(run(1), at(5), Some("ses-real".parse().unwrap()))
            .unwrap();
        member.end_run(at(6), RunEnd::Stopped).unwrap();
        member
            .begin_run(run(2), at(7), Some("ses-daemon".parse().unwrap()))
            .unwrap();

        member.forget_unnamed_session().unwrap();
        member.end_run(at(8), RunEnd::Stopped).unwrap();

        assert_eq!(member.runs()[1].session(), None);
        assert_eq!(member.last_session().map(SessionId::as_str), Some("ses-real"));
    }

    #[test]
    fn forgetting_a_session_without_a_running_run_is_refused() {
        let mut member = codex();

        assert_eq!(member.forget_unnamed_session(), Err(RunError::NotRunning));
    }

    // ---- questions ----------------------------------------------------------------------------------------------

    #[test]
    fn rounds_of_questions_are_asked_and_answered_one_after_another() {
        let mut member = codex();

        member.ask_question(asked(1, 5)).unwrap();
        assert_eq!(member.open_question().map(Question::number), Some(nz(1)));
        member
            .answer_question(nz(1), at(9), AnsweredVia::Command, None)
            .unwrap();
        assert!(member.open_question().is_none());
        member.ask_question(asked(2, 20)).unwrap();

        assert_eq!(member.questions().len(), 2);
        assert_eq!(member.open_question().map(Question::number), Some(nz(2)));
    }

    #[test]
    fn a_new_round_waits_for_the_answer_to_the_last() {
        let mut member = codex();
        member.ask_question(asked(1, 5)).unwrap();

        let err = member.ask_question(asked(2, 6)).unwrap_err();

        assert_eq!(err, QuestionError::StillOpen { number: nz(1) });
        assert_eq!(member.questions().len(), 1);
    }

    #[test]
    fn rounds_count_from_one_without_gaps_or_repeats() {
        let mut member = codex();
        assert_eq!(
            member.ask_question(asked(2, 5)),
            Err(QuestionError::WrongNumber {
                expected: nz(1),
                got: nz(2)
            })
        );
        member.ask_question(asked(1, 5)).unwrap();
        member
            .answer_question(nz(1), at(6), AnsweredVia::Dashboard, None)
            .unwrap();

        for wrong in [1, 3] {
            assert_eq!(
                member.ask_question(asked(wrong, 7)),
                Err(QuestionError::WrongNumber {
                    expected: nz(2),
                    got: nz(wrong)
                })
            );
        }
        assert_eq!(member.questions().len(), 1);
    }

    #[test]
    fn answering_needs_an_open_round_and_a_time_not_before_the_question() {
        let mut member = codex();
        assert_eq!(
            member.answer_question(nz(1), at(6), AnsweredVia::Command, None),
            Err(QuestionError::NoSuchQuestions { number: nz(1) })
        );
        member.ask_question(asked(1, 5)).unwrap();

        let early = member
            .answer_question(nz(1), at(4), AnsweredVia::Command, None)
            .unwrap_err();

        assert_eq!(
            early,
            QuestionError::AnswerBeforeQuestion(AnswerBeforeQuestion {
                number: nz(1),
                asked_at: at(5),
                answered_at: at(4)
            })
        );
        assert!(member.open_question().is_some());
        member
            .answer_question(nz(1), at(6), AnsweredVia::Command, None)
            .unwrap();
        assert_eq!(
            member.answer_question(nz(1), at(7), AnsweredVia::SavedFile, None),
            Err(QuestionError::AlreadyAnswered { number: nz(1) })
        );
        assert_eq!(
            member.answer_question(nz(2), at(7), AnsweredVia::SavedFile, None),
            Err(QuestionError::NoSuchQuestions { number: nz(2) })
        );
        let kept = member.questions().first().map(|q| q.state().clone());
        assert_eq!(
            kept,
            Some(QuestionState::Answered {
                at: at(6),
                via: AnsweredVia::Command,
                by: None
            })
        );
    }

    // ---- json ---------------------------------------------------------------------------------------------------

    /// A member with a finished run, a going run and two rounds of questions.
    fn busy() -> Member {
        let mut member = codex();
        member.begin_run(run(1), at(5), Some("ses-1".parse().unwrap())).unwrap();
        member
            .end_run(
                at(9),
                RunEnd::Reported {
                    outcome: RunOutcome::Questions,
                },
            )
            .unwrap();
        member.ask_question(asked(1, 9)).unwrap();
        member
            .answer_question(nz(1), at(30), AnsweredVia::SavedFile, None)
            .unwrap();
        member.ask_question(asked(2, 40)).unwrap();
        member.begin_run(run(2), at(31), None).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member
    }

    #[test]
    fn a_member_with_runs_and_questions_round_trips_through_json() {
        let member = busy();

        let value = serde_json::to_value(&member).unwrap();

        assert_eq!(value["task"], json!("task-20261111-153001-k3x9"));
        assert_eq!(value["agent"], json!({"tier": "normal", "name": "codex-1"}));
        assert_eq!(value["status"], json!("running"));
        assert_eq!(value["runs"].as_array().map(Vec::len), Some(2));
        assert_eq!(value["questions"].as_array().map(Vec::len), Some(2));
        assert_eq!(serde_json::from_value::<Member>(value).unwrap(), member);
    }

    #[test]
    fn a_member_without_runs_or_questions_is_written_and_read_with_them_empty() {
        let member = codex();

        let value = serde_json::to_value(&member).unwrap();
        let without = json!({"task": "task-20261111-153001-k3x9", "agent": {"tier": "normal", "name": "codex-1"}, "status": "queued"});

        // A member written before plans keeps none; the one written now keeps theirs.
        assert_eq!(
            serde_json::from_value::<Member>(without).unwrap(),
            Member::without_plan(task(1), normal("codex-1"))
        );
        assert_eq!(serde_json::from_value::<Member>(value).unwrap(), member);
    }

    /// The member of `busy`, as JSON, to be spoiled.
    fn busy_json() -> serde_json::Value {
        serde_json::to_value(busy()).unwrap()
    }

    #[test]
    fn the_answers_about_a_plan_wait_for_one_run_and_survive_json() {
        let mut member = Member::new(task(1), normal("codex-1"));

        member.plan_answered(nz(3));

        assert_eq!(member.plan().and_then(PlanKeeping::unread_answers), Some(nz(3)));
        let value = serde_json::to_value(&member).unwrap();
        let mut read: Member = serde_json::from_value(value).unwrap();
        assert_eq!(read, member);
        assert_eq!(read.take_unread_plan_answers(), Some(nz(3)));
        assert_eq!(read.take_unread_plan_answers(), None);
    }

    #[test]
    fn a_task_created_before_plans_has_no_unread_answers_about_one() {
        let mut member = Member::without_plan(task(1), normal("codex-1"));

        member.plan_answered(nz(3));

        assert_eq!(member.take_unread_plan_answers(), None);
    }

    #[test]
    fn the_reason_that_waits_is_taken_by_one_run_only() {
        let mut member = Member::new(task(1), normal("codex-1"));
        member.send_back(PlanReason::Unfinished {
            steps: vec![item("1.2")],
        });

        let first = member.take_plan_reason();
        let second = member.take_plan_reason();

        assert_eq!(
            first,
            Some(PlanReason::Unfinished {
                steps: vec![item("1.2")]
            })
        );
        assert_eq!(second, None);
        assert_eq!(member.plan().map(PlanKeeping::sent_back), Some(1));
    }

    #[test]
    fn sending_back_once_more_grants_and_counts_one_send_back_and_opens_the_plan_again() {
        let mut member = Member::new(task(1), normal("codex-1"));
        member.send_back(PlanReason::Missing);
        assert_eq!(member.take_plan_reason(), Some(PlanReason::Missing));
        member.plan_asked(nz(2));

        member.send_back_once_more();

        let keeping = member.plan().expect("the member keeps its plan");
        assert_eq!(
            (
                keeping.sent_back(),
                keeping.granted(),
                keeping.stage(),
                keeping.pending()
            ),
            (2, 1, PlanStage::Open, None)
        );
    }

    #[test]
    fn a_task_created_before_plans_has_no_reason_and_nothing_to_send_back_once_more() {
        let mut member = Member::without_plan(task(1), normal("codex-1"));

        member.send_back_once_more();

        assert_eq!(member.take_plan_reason(), None);
        assert_eq!(member.plan(), None);
    }

    #[test]
    fn a_member_written_before_the_plans_keeps_none_and_loads() {
        let wire = json!({"task": "task-20261111-153001-k3x9", "agent": {"tier": "normal", "name": "codex-1"}, "status": "queued"});

        let member: Member = serde_json::from_value(wire).unwrap();

        assert_eq!(member.plan(), None);
    }

    #[test]
    fn a_member_written_before_the_notified_tip_loads_without_it_and_writes_a_tip_back() {
        let wire = json!({"task": "task-20261111-153001-k3x9", "agent": {"tier": "normal", "name": "codex-1"}, "status": "queued"});
        let member: Member = serde_json::from_value(wire).unwrap();
        assert_eq!(member.coordinator_notified_tip(), None);

        let tip: CommitId = "0123456789abcdef0123456789abcdef01234567".parse().unwrap();
        let mut told = member.clone();
        told.set_coordinator_notified_tip(Some(tip.clone()));
        let value = serde_json::to_value(&told).unwrap();

        assert_eq!(
            value["coordinator_notified_tip"],
            json!("0123456789abcdef0123456789abcdef01234567")
        );
        let back: Member = serde_json::from_value(value).unwrap();
        assert_eq!(back.coordinator_notified_tip(), Some(&tip));
    }

    #[test]
    fn a_new_member_keeps_its_plan_with_nothing_sent_back_and_writes_it_with_the_member() {
        let member = Member::new(task(1), normal("codex-1"));

        let value = serde_json::to_value(&member).unwrap();

        assert_eq!(value["plan"], json!({"sent_back": 0, "granted": 0, "stage": "open"}));
        assert_eq!(serde_json::from_value::<Member>(value).unwrap(), member);
    }

    #[test]
    fn a_member_sent_back_keeps_the_count_and_the_reason_until_a_run_takes_it() {
        let mut member = Member::new(task(1), normal("codex-1"));
        let reason = PlanReason::Missing;

        member.send_back(reason.clone());

        let keeping = member.plan().expect("the member keeps its plan");
        assert_eq!(keeping.sent_back(), 1);
        assert_eq!(keeping.stage(), PlanStage::Open);
        assert_eq!(keeping.pending(), Some(&reason));
        let value = serde_json::to_value(&member).unwrap();
        assert_eq!(serde_json::from_value::<Member>(value).unwrap(), member);
    }

    #[test]
    fn a_task_created_before_plans_never_keeps_one() {
        let mut member = Member::without_plan(task(1), normal("codex-1"));

        member.send_back(PlanReason::Missing);
        member.plan_asked(nz(1));
        member.grant_another_send_back();
        member.release_plan();

        assert_eq!(member.plan(), None);
    }

    #[test]
    fn the_human_gives_back_one_more_send_back_and_releases_the_plan_for_good() {
        let mut member = Member::new(task(1), normal("codex-1"));
        member.ask_question(asked(1, 10)).unwrap();

        member.grant_another_send_back();
        let keeping = member.plan().expect("the member keeps its plan");
        assert_eq!(keeping.granted(), 1);
        assert_eq!(keeping.stage(), PlanStage::Open);

        member
            .answer_question(nz(1), at(20), AnsweredVia::Command, None)
            .unwrap();
        member.release_plan();
        let keeping = member.plan().expect("the member keeps its plan");
        assert_eq!(keeping.stage(), PlanStage::Released);
        assert_eq!(keeping.pending(), None);
    }

    #[test]
    fn a_question_about_a_plan_moves_the_stage_while_it_waits() {
        let mut member = Member::new(task(1), normal("codex-1"));

        member.plan_asked(nz(4));

        assert_eq!(
            member.plan().map(PlanKeeping::stage),
            Some(PlanStage::Asked { question: nz(4) })
        );
        let reason = PlanReason::Missing;
        member.send_back(reason.clone());
        assert_eq!(member.plan().and_then(PlanKeeping::pending), Some(&reason));
    }

    #[test]
    fn the_reason_that_waits_for_a_run_survives_json() {
        for reason in [
            PlanReason::Missing,
            PlanReason::Unreadable {
                line: Some(nz(3)),
                detail: "invalid stage number".to_owned(),
            },
            PlanReason::Unfinished {
                steps: vec![item("2.1")],
            },
            PlanReason::LostStep {
                steps: vec![item("1.1")],
            },
        ] {
            let mut member = Member::new(task(1), normal("codex-1"));
            member.send_back(reason.clone());
            member.plan_asked(nz(2));

            let text = serde_json::to_string(&member).unwrap();
            let back: Member = serde_json::from_str(&text).unwrap();

            assert_eq!(back, member, "{text}");
            assert_eq!(back.plan().and_then(PlanKeeping::pending), Some(&reason));
        }
    }

    #[test]
    fn a_run_that_goes_but_is_not_the_last_is_refused_when_read() {
        let mut value = busy_json();
        value["runs"][0]["state"] = json!({"status": "running"});

        let wire: MemberWire = serde_json::from_value(value).unwrap();

        assert_eq!(
            Member::try_from(wire),
            Err(MemberError::RunningNotLast {
                task: task(1),
                run: run(1)
            })
        );
    }

    #[test]
    fn two_runs_with_one_id_are_refused_when_read() {
        let mut value = busy_json();
        value["runs"][1]["id"] = value["runs"][0]["id"].clone();

        let wire: MemberWire = serde_json::from_value(value).unwrap();

        assert_eq!(
            Member::try_from(wire),
            Err(MemberError::DuplicateRun {
                task: task(1),
                run: run(1)
            })
        );
    }

    #[test]
    fn rounds_that_are_out_of_order_or_open_before_the_last_are_refused_when_read() {
        let mut skipping = busy_json();
        skipping["questions"][1]["number"] = json!(3);
        let mut open_first = busy_json();
        open_first["questions"][0]["state"] = json!({"status": "open"});

        let skipping: MemberWire = serde_json::from_value(skipping).unwrap();
        let open_first: MemberWire = serde_json::from_value(open_first).unwrap();

        assert_eq!(
            Member::try_from(skipping),
            Err(MemberError::Questions {
                task: task(1),
                source: QuestionError::WrongNumber {
                    expected: nz(2),
                    got: nz(3)
                }
            })
        );
        assert_eq!(
            Member::try_from(open_first),
            Err(MemberError::Questions {
                task: task(1),
                source: QuestionError::StillOpen { number: nz(1) }
            })
        );
    }

    #[test]
    fn a_member_with_an_unknown_field_or_status_is_refused() {
        let mut extra = busy_json();
        extra["extra"] = json!(1);
        let mut status = busy_json();
        status["status"] = json!("sleeping");

        assert_refused::<Member>(&extra);
        assert_refused::<Member>(&status);
    }

    // ---- the last possible number -------------------------------------------------------------------------------

    #[test]
    fn after_the_last_possible_round_has_been_answered_no_further_round_is_accepted() {
        let mut last = asked(u32::MAX, 10);
        last.answer(at(20), AnsweredVia::Command, None).unwrap();

        let err = check_next_question(Some(&last), &asked(u32::MAX, 30)).unwrap_err();

        assert_eq!(err, QuestionError::NumbersExhausted { last: nz(u32::MAX) });
    }

    #[test]
    fn the_round_before_the_last_possible_one_is_still_followed_by_it() {
        let mut before = asked(u32::MAX - 1, 10);
        before.answer(at(20), AnsweredVia::Command, None).unwrap();

        assert_eq!(check_next_question(Some(&before), &asked(u32::MAX, 30)), Ok(()));
        assert_eq!(
            check_next_question(Some(&before), &asked(u32::MAX - 1, 30)),
            Err(QuestionError::WrongNumber {
                expected: nz(u32::MAX),
                got: nz(u32::MAX - 1)
            })
        );
    }
}

#[cfg(test)]
#[path = "member/shift_tests.rs"]
mod shift_tests;

#[cfg(test)]
#[path = "member/shift_compatibility_tests.rs"]
mod shift_compatibility_tests;

#[cfg(test)]
#[path = "member/released_to_lead_tests.rs"]
mod released_to_lead_tests;

#[cfg(test)]
#[path = "member/idle_tests.rs"]
mod idle_tests;

#[cfg(test)]
#[path = "member/git_boundary_tests.rs"]
mod git_boundary_tests;
