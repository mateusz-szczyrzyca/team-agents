//! What a task keeps of its plan: how often its runs went back for it, and what the human answered (`docs/plan.md`).
//!
//! A member keeps a [`PlanKeeping`] from the moment this version creates its task: a task written before this version
//! has none (`None`), and its runs are never sent back for its plan. What is kept is a stage, two counts and the reason
//! of a send-back that no run has delivered yet, so a restart of the daemon loses nothing of it.

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::run::RunEnd;
use crate::decide::outcome::Pause;
use crate::ids::{ItemId, RunId};
use crate::task_list::requirements::RequirementId;

/// The record of a finished run whose plan checks or settlement are in progress (`docs/state.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunningPlanCheck {
    /// The run whose end is being judged and settled.
    pub run: RunId,
    /// How the run ended.
    pub end: RunEnd,
    /// The pause the run's end implies, when it ended with a provider limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause: Option<Pause>,
    /// Whether the run made progress before it ended.
    #[serde(default)]
    pub made_progress: bool,
    /// The agent's final message of the run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_message: Option<String>,
    /// When the CLI run ended, before its plan command checks started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<super::Timestamp>,
}

/// A task-authored step that the harness actually wrote into an item's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeededStep {
    /// The number of the step in the written plan.
    pub id: ItemId,
    /// The task author's title, used together with the number to identify the step.
    pub title: String,
}

/// A step a plan lost, with the title the last version that had it gave it: told with the send-back, so that the agent
/// can put the step back word for word without the plan history, which it cannot read (#1113).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LostTitle {
    /// The number of the lost step.
    pub id: ItemId,
    /// Its title in the last version of the plan that had it.
    pub title: String,
}

/// Where the task is with its plan: going back until it is clean, asked about, or released by the human.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStage {
    /// A run that ends done against an unclean plan goes back, until the limit.
    #[default]
    Open,
    /// The limit was reached and the human was asked about the plan in the task's questions `question`.
    Asked {
        /// The questions of the task the human was asked, as the task numbers them.
        question: NonZeroU32,
    },
    /// The human said to go on as it is: no run is sent back again, and the plan is still recorded.
    Released,
}

/// Why a run that ended done was sent back for its task's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlanReason {
    /// The task wrote no plan.
    Missing,
    /// The plan does not parse: `line` is the line of the fault when the reader names one.
    Unreadable {
        /// The line of the fault, counted from 1.
        line: Option<NonZeroU32>,
        /// What is wrong, in a line, as the reader says it.
        detail: String,
    },
    /// Steps are still to do or in hand.
    Unfinished {
        /// The steps, in the order of the plan.
        steps: Vec<ItemId>,
    },
    /// Steps the version before had are gone.
    LostStep {
        /// The steps, in the order of the version before.
        steps: Vec<ItemId>,
    },
    /// A task-authored worker step actually seeded by the harness is missing or renamed.
    WorkerStepDropped(
        /// The number assigned to the task-authored step in the seeded plan.
        #[serde(with = "worker_step_id")]
        ItemId,
    ),
    /// A step check failed or timed out.
    Mismatch {
        /// The step ID.
        step: ItemId,
        /// The step title.
        #[serde(default)]
        title: String,
        /// The check that was executed, if any.
        #[serde(default)]
        check: Option<String>,
        /// Why the check failed.
        #[serde(default)]
        reason: Option<String>,
        /// The trailing lines of the check's output.
        #[serde(default)]
        tail: String,
    },
    /// Steps that are not given up name no requirement of the item in their `For:` line, or name one it does not have.
    NoRequirement {
        /// The steps with no `For:` line, in the order of the plan.
        without: Vec<ItemId>,
        /// The steps that name a requirement the item does not have, in the order of the plan.
        unknown: Vec<ItemId>,
        /// The requirements the item has, in order: `R1`, ..., `K1`, ....
        known: Vec<RequirementId>,
    },
    /// Both a plan fault (`LostStep` or `Unfinished`) and a step check [`Self::Mismatch`] occurred on the same run.
    FaultAndMismatch {
        /// The structural plan fault (`LostStep` or `Unfinished`).
        fault: PlanFault,
        /// The step check mismatch.
        mismatch: StepMismatch,
    },
    /// The questions file the agent wrote when ending `STATUS: QUESTIONS` could not be read or parsed.
    QuestionsUnreadable {
        /// The questions number that could not be read.
        number: NonZeroU32,
        /// What is wrong with the questions file, as the reader says it.
        detail: String,
    },
}

/// A structural fault of a parsed plan that can occur alongside a step check mismatch (`LostStep` or `Unfinished`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlanFault {
    /// Steps are still to do or in hand.
    Unfinished {
        /// The steps, in the order of the plan.
        steps: Vec<ItemId>,
    },
    /// Steps the version before had are gone.
    LostStep {
        /// The steps, in the order of the version before.
        steps: Vec<ItemId>,
    },
}

/// A step check that failed or timed out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepMismatch {
    /// The step ID.
    pub step: ItemId,
    /// The step title.
    #[serde(default)]
    pub title: String,
    /// The check that was executed, if any.
    #[serde(default)]
    pub check: Option<String>,
    /// Why the check failed.
    #[serde(default)]
    pub reason: Option<String>,
    /// The trailing lines of the check's output.
    #[serde(default)]
    pub tail: String,
}

impl PlanReason {
    /// Combines a structural [`PlanFault`] and a [`StepMismatch`] into a single [`Self::FaultAndMismatch`] bounce reason.
    #[must_use]
    pub const fn fault_and_mismatch(fault: PlanFault, mismatch: StepMismatch) -> Self {
        Self::FaultAndMismatch { fault, mismatch }
    }

    /// The steps this reason finds lost, alone or beside a failed step check; empty for any other reason.
    #[must_use]
    pub fn lost_steps(&self) -> &[ItemId] {
        match self {
            Self::LostStep { steps }
            | Self::FaultAndMismatch {
                fault: PlanFault::LostStep { steps },
                ..
            } => steps,
            Self::Missing
            | Self::Unreadable { .. }
            | Self::Unfinished { .. }
            | Self::WorkerStepDropped(_)
            | Self::NoRequirement { .. }
            | Self::Mismatch { .. }
            | Self::FaultAndMismatch { .. }
            | Self::QuestionsUnreadable { .. } => &[],
        }
    }

    /// Builds a [`Self::QuestionsUnreadable`] send-back reason for questions file `number` and error `detail`.
    #[must_use]
    pub fn questions_unreadable(number: NonZeroU32, detail: impl Into<String>) -> Self {
        Self::QuestionsUnreadable {
            number,
            detail: detail.into(),
        }
    }
}

/// What a task keeps of its plan: the count of its send-backs, what the human granted, the stage, and a reason that
/// waits for the run it goes to.
///
/// Made only by this module (private fields), through the operations below, so that within one pass of an item the
/// counts never go back and a released plan keeps no reason. A pass ends when the plan of its last run is accepted at
/// `DONE` (`accept`): the next send-back then starts a new pass with a count of its own, and the grants of the old pass
/// are dropped with it. The plan belongs to the item: when a run starts another item, the keeping is closed and the
/// counts, the stage and what waits for a run start again (`close_for_next_item`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PlanKeeping {
    /// How many times the task's runs went back for its plan; in the state, so it survives a restart.
    sent_back: u32,
    /// Send-backs the human granted beyond `[plan] bounces`.
    granted: u32,
    /// Whether the plan of the task's last run was accepted at `DONE`: the count of send-backs then belongs to a pass
    /// that is over, and the next send-back starts a new one. Not written when `false`, so older states stay as they are.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    accepted: bool,
    /// Where the task is with its plan.
    stage: PlanStage,
    /// Whether the task was created under step judging (`#163` or newer) and therefore bounces on a step check
    /// mismatch. Tasks created between `0.35.0` and `#163` have a plan record without this marker.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    judging: bool,
    /// Whether the task's first run was started under numbered requirements: its plan names the requirements of its
    /// item in `For:` lines, and a run that reports `DONE` with a step that names none is sent back. A task whose first
    /// run started before has no marker and is sent back only once its plan has a `For:` line.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    requirements_tied: bool,
    /// The reason of a send-back the next run of the task delivers; `None` when none waits, and not written then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pending: Option<PlanReason>,
    /// The questions about the plan the human answered and no run has been given yet; `None` when there are none.
    #[serde(skip_serializing_if = "Option::is_none")]
    unread_answers: Option<NonZeroU32>,
    /// Step checks that were refused because they ran the gate, to be told on the next run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    refused_gate: Vec<(ItemId, String)>,
    /// A finished run whose command checks or plan settlement are in progress; `None` when none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    running_check: Option<RunningPlanCheck>,
    /// Identities written from the task file; absent in states made before plan seeding.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    seeded_steps: Vec<SeededStep>,
    /// The titles of the steps the last send-back or question found lost; absent in states made before #1113, and not
    /// written when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lost_titles: Vec<LostTitle>,
}

impl PlanKeeping {
    /// The task-authored steps actually written for the current item.
    #[must_use]
    pub fn seeded_steps(&self) -> &[SeededStep] {
        &self.seeded_steps
    }

    /// Records the steps actually written for the current item.
    pub fn record_seeded_steps(&mut self, steps: Vec<SeededStep>) {
        self.seeded_steps = steps;
    }

    /// The titles of the steps the last send-back or question about the plan found lost.
    #[must_use]
    pub fn lost_titles(&self) -> &[LostTitle] {
        &self.lost_titles
    }

    /// Keeps `titles` as the titles of the steps the send-back or question being made found lost, in place of those of
    /// the one before.
    pub(super) fn keep_lost_titles(&mut self, titles: Vec<LostTitle>) {
        self.lost_titles = titles;
    }

    /// The plan keeping of a new task created under step judging (`#163` or newer).
    #[must_use]
    pub fn new() -> Self {
        Self {
            judging: true,
            ..Self::default()
        }
    }

    /// Whether the task was created under numbered requirements, so that every step of its plan must name one.
    #[must_use]
    pub const fn requirements_tied(&self) -> bool {
        self.requirements_tied
    }

    /// Whether the task was created under step judging (`#163` or newer) and therefore bounces on a step check
    /// mismatch.
    #[must_use]
    pub const fn judging(&self) -> bool {
        self.judging
    }

    /// Marks the task as started under numbered requirements: the first run of a task is given them in its prompt.
    pub(super) const fn tie_requirements(&mut self) {
        self.requirements_tied = true;
    }

    /// Sets whether the task's plan was created under step judging.
    pub(super) const fn set_judging(&mut self, judging: bool) {
        self.judging = judging;
    }

    /// A copy of this plan keeping without the `judging` marker on the inner object when serialized inside
    /// [`super::Member`].
    #[must_use]
    pub(super) fn without_judging_marker(&self) -> Self {
        let mut copy = self.clone();
        copy.judging = false;
        copy
    }

    /// How many times the task's runs went back for its plan.
    #[must_use]
    pub const fn sent_back(&self) -> u32 {
        self.sent_back
    }

    /// Send-backs the human granted beyond `[plan] bounces`.
    #[must_use]
    pub const fn granted(&self) -> u32 {
        self.granted
    }

    /// Where the task is with its plan.
    #[must_use]
    pub const fn stage(&self) -> PlanStage {
        self.stage
    }

    /// The questions about the plan whose answers no run has been given yet; `None` when there are none.
    #[must_use]
    pub const fn unread_answers(&self) -> Option<NonZeroU32> {
        self.unread_answers
    }

    /// The reason the next run of the task delivers, when one waits.
    #[must_use]
    pub const fn pending(&self) -> Option<&PlanReason> {
        self.pending.as_ref()
    }

    /// Counts a send-back of the task, which its next run delivers with `reason`.
    pub(super) fn send_back(&mut self, reason: PlanReason) {
        self.start_count_again_if_accepted();
        self.sent_back = self.sent_back.saturating_add(1);
        self.pending = Some(reason);
    }

    /// Records that the human was asked about the plan in questions `question`.
    pub(super) fn asked(&mut self, question: NonZeroU32) {
        self.stage = PlanStage::Asked { question };
    }

    /// Counts one send-back the human granted beyond `[plan] bounces`.
    pub(super) fn grant_another(&mut self) {
        self.granted = self.granted.saturating_add(1);
    }

    /// Marks that the plan of the task's last run was accepted at `DONE`: the next send-back starts a new count.
    pub(super) fn accept(&mut self) {
        self.accepted = true;
    }

    /// The send-backs that count against the limit now: none once the plan was accepted, as its pass is over.
    #[must_use]
    pub const fn spent(&self) -> u32 {
        if self.accepted { 0 } else { self.sent_back }
    }

    /// The send-backs the task may take before the human is asked: `bounces` plus the grants of the current pass,
    /// and `bounces` alone once the plan was accepted (the grants of that pass are dropped with it).
    #[must_use]
    pub const fn limit(&self, bounces: u32) -> u32 {
        if self.accepted {
            bounces
        } else {
            bounces.saturating_add(self.granted)
        }
    }

    /// Starts a new count of send-backs when the plan of the last run was accepted: the count and the grants of the
    /// pass that is over are dropped, and the mark is cleared.
    fn start_count_again_if_accepted(&mut self) {
        if self.accepted {
            self.sent_back = 0;
            self.granted = 0;
            self.accepted = false;
        }
    }

    /// The human said to go on as it is: no run is sent back again, and no reason waits.
    pub(super) fn release(&mut self) {
        self.stage = PlanStage::Released;
        self.pending = None;
    }

    /// The reason that waits for the next run, taken out.
    pub(super) fn take_pending(&mut self) -> Option<PlanReason> {
        self.pending.take()
    }

    /// One more send-back, granted and counted, with the stage open again.
    pub(super) fn once_more(&mut self) {
        self.start_count_again_if_accepted();
        self.granted = self.granted.saturating_add(1);
        self.sent_back = self.sent_back.saturating_add(1);
        self.stage = PlanStage::Open;
    }

    /// The human answered questions `question` about the plan: the next run is given them.
    pub(super) fn answered(&mut self, question: NonZeroU32) {
        self.unread_answers = Some(question);
    }

    /// The answered questions no run has been given yet, taken out.
    pub(super) fn take_unread_answers(&mut self) -> Option<NonZeroU32> {
        self.unread_answers.take()
    }

    /// Records that `command` of `step` was refused because it ran the gate.
    pub(super) fn add_refused_gate(&mut self, step: ItemId, command: String) {
        if !self.refused_gate.iter().any(|(s, c)| *s == step && *c == command) {
            self.refused_gate.push((step, command));
        }
    }

    /// The refused gate notices for the next run, if any.
    #[must_use]
    pub fn refused_gate(&self) -> &[(ItemId, String)] {
        &self.refused_gate
    }

    /// The refused gate notices for the next run, taken out.
    pub(super) fn take_refused_gate(&mut self) -> Vec<(ItemId, String)> {
        std::mem::take(&mut self.refused_gate)
    }

    /// The finished run whose command checks or plan settlement are in progress, when one is.
    #[must_use]
    pub const fn running_check(&self) -> Option<&RunningPlanCheck> {
        self.running_check.as_ref()
    }

    /// Sets or clears the record of a finished run whose command checks or plan settlement are in progress.
    pub(super) fn set_running_check(&mut self, check: Option<RunningPlanCheck>) {
        self.running_check = check;
    }

    /// The task starts another item: its send-backs, grants, stage, waiting reasons and answers start again, as a
    /// first run's do. Whether the task was created under step judging and whether its requirements are tied are kept.
    pub(super) fn close_for_next_item(&mut self) {
        self.sent_back = 0;
        self.granted = 0;
        self.accepted = false;
        self.stage = PlanStage::Open;
        self.pending = None;
        self.unread_answers = None;
        self.refused_gate.clear();
        self.running_check = None;
        self.seeded_steps.clear();
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "plan/seed/tests.rs"]
mod seed_tests;

/// Keeps a dropped step as an object under the internally tagged reason enum.
mod worker_step_id {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::ids::ItemId;

    /// The persisted identity of a dropped task-authored step.
    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Wire {
        /// The number used in the seeded plan.
        step: ItemId,
    }

    /// Serializes the identity as an object, propagating the serializer's error.
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's with serializer passes the field by reference"
    )]
    pub(super) fn serialize<S: Serializer>(step: &ItemId, serializer: S) -> Result<S::Ok, S::Error> {
        Wire { step: *step }.serialize(serializer)
    }

    /// Reads the identity object, rejecting missing, invalid or unknown fields.
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<ItemId, D::Error> {
        Wire::deserialize(deserializer).map(|wire| wire.step)
    }
}
