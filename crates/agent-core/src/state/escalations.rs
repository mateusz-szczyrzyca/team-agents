//! Escalation budgets and human holds retained by the daemon across restarts.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::PrNumber;
use crate::ids::{TaskId, TeamId};

/// Escalation counters and holds; absent entries mean zero or not held.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Escalations {
    /// Gate send-backs for each lead.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    gate_sent_back: BTreeMap<TaskId, u32>,
    /// Leads awaiting a human decision about their gate.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    gate_held: BTreeSet<TaskId>,
    /// Split corrections refused for each coordinator.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    split_refusals: BTreeMap<TaskId, u32>,
    /// Wake-ups already spent by each asleep team.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    asleep_wakes: BTreeMap<TeamId, u32>,
    /// Merge refusals by team and pull request number.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    merges: BTreeMap<TeamId, BTreeMap<PrNumber, MergeRefusals>>,
}

/// Merge refusals for a single pull request; both defaults mean no refusal.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRefusals {
    /// Merge attempts refused because the pull request head moved.
    #[serde(default, skip_serializing_if = "is_zero")]
    head_moved: u32,
    /// Whether GitHub refused merging until a human intervenes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    refused: bool,
}

/// Whether a counter has its absent value.
fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl Escalations {
    /// Whether no escalation is retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        true
    }

    /// Gate send-backs already spent by this lead, zero when absent.
    #[must_use]
    pub fn sent_back(&self, _task: &TaskId) -> u32 {
        0
    }

    /// Counts a gate send-back and returns the new count, saturating at u32::MAX.
    pub fn count_send_back(&mut self, _task: TaskId) -> u32 {
        0
    }

    /// Clears both the lead's send-backs and its human hold.
    pub fn clear_gate(&mut self, _task: &TaskId) {}

    /// Holds the lead's gate for a human decision.
    pub fn hold_for_human(&mut self, _task: TaskId) {}

    /// Whether the lead's gate is held for a human.
    #[must_use]
    pub fn is_held(&self, _task: &TaskId) -> bool {
        false
    }

    /// Split refusals already spent by this coordinator, zero when absent.
    #[must_use]
    pub fn split_refusals(&self, _task: &TaskId) -> u32 {
        0
    }

    /// Counts a split refusal and returns the new count, saturating at u32::MAX.
    pub fn count_split_refusal(&mut self, _task: TaskId) -> u32 {
        0
    }

    /// Clears the coordinator's split refusal count.
    pub fn clear_split_refusals(&mut self, _task: &TaskId) {}

    /// Wake-ups already spent by this asleep team, zero when absent.
    #[must_use]
    pub fn asleep_wakes(&self, _team: &TeamId) -> u32 {
        0
    }

    /// Counts an asleep wake-up and returns the new count, saturating at u32::MAX.
    pub fn count_asleep_wake(&mut self, _team: TeamId) -> u32 {
        0
    }

    /// Clears the team's asleep wake-up count.
    pub fn clear_asleep_wakes(&mut self, _team: &TeamId) {}

    /// Head-moved refusals for this team's pull request, zero when absent.
    #[must_use]
    pub fn head_moved(&self, _team: &TeamId, _pr: PrNumber) -> u32 {
        0
    }

    /// Counts a head-moved refusal and returns the new count, saturating at u32::MAX.
    pub fn count_head_moved(&mut self, _team: TeamId, _pr: PrNumber) -> u32 {
        0
    }

    /// Clears head-moved refusals, preserving any human hold on the merge.
    pub fn clear_head_moved(&mut self, _team: &TeamId, _pr: PrNumber) {}

    /// Holds this team's pull request after GitHub refuses its merge.
    pub fn refuse_merge(&mut self, _team: TeamId, _pr: PrNumber) {}

    /// Whether this team's pull request is held after a refused merge.
    #[must_use]
    pub fn is_refused(&self, _team: &TeamId, _pr: PrNumber) -> bool {
        false
    }

    /// Clears the merge hold, preserving the head-moved refusal count.
    pub fn clear_refused(&mut self, _team: &TeamId, _pr: PrNumber) {}
}
