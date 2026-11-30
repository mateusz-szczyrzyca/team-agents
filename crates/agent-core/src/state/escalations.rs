//! Escalation budgets and human holds retained by the daemon across restarts.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Deserializer, Serialize};

use super::PrNumber;
use crate::ids::{TaskId, TeamId};

/// Escalation counters and holds; absent entries mean zero or not held.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
    /// Steps already taken for each member that sleeps with its item unfinished.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    stuck_wakes: BTreeMap<TaskId, u32>,
    /// Merge refusals by team and pull request number.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "read_merges"
    )]
    merges: BTreeMap<TeamId, BTreeMap<PrNumber, MergeRefusals>>,
}

/// Merge refusals for a single pull request; both defaults mean no refusal.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeRefusals {
    /// Merge attempts refused because the pull request head moved.
    #[serde(default, skip_serializing_if = "is_zero")]
    head_moved: u32,
    /// Whether GitHub refused merging until a human intervenes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    refused: bool,
}

/// Whether a counter has its absent value.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes the field by reference"
)]
fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl Escalations {
    /// Whether no escalation is retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.gate_sent_back.is_empty()
            && self.gate_held.is_empty()
            && self.split_refusals.is_empty()
            && self.asleep_wakes.is_empty()
            && self.stuck_wakes.is_empty()
            && self.merges.is_empty()
    }

    /// Gate send-backs already spent by this lead, zero when absent.
    #[must_use]
    pub fn sent_back(&self, task: &TaskId) -> u32 {
        self.gate_sent_back.get(task).copied().unwrap_or(0)
    }

    /// Counts a gate send-back and returns the new count, saturating at `u32::MAX`.
    pub fn count_send_back(&mut self, task: TaskId) -> u32 {
        let count = self.gate_sent_back.entry(task).or_default();
        *count = count.saturating_add(1);
        *count
    }

    /// Clears both the lead's send-backs and its human hold.
    pub fn clear_gate(&mut self, task: &TaskId) {
        self.gate_sent_back.remove(task);
        self.gate_held.remove(task);
    }

    /// Holds the lead's gate for a human decision.
    pub fn hold_for_human(&mut self, task: TaskId) {
        self.gate_held.insert(task);
    }

    /// Whether the lead's gate is held for a human.
    #[must_use]
    pub fn is_held(&self, task: &TaskId) -> bool {
        self.gate_held.contains(task)
    }

    /// Split refusals already spent by this coordinator, zero when absent.
    #[must_use]
    pub fn split_refusals(&self, task: &TaskId) -> u32 {
        self.split_refusals.get(task).copied().unwrap_or(0)
    }

    /// Counts a split refusal and returns the new count, saturating at `u32::MAX`.
    pub fn count_split_refusal(&mut self, task: TaskId) -> u32 {
        let count = self.split_refusals.entry(task).or_default();
        *count = count.saturating_add(1);
        *count
    }

    /// Clears the coordinator's split refusal count.
    pub fn clear_split_refusals(&mut self, task: &TaskId) {
        self.split_refusals.remove(task);
    }

    /// Wake-ups already spent by this asleep team, zero when absent.
    #[must_use]
    pub fn asleep_wakes(&self, team: &TeamId) -> u32 {
        self.asleep_wakes.get(team).copied().unwrap_or(0)
    }

    /// Counts an asleep wake-up and returns the new count, saturating at `u32::MAX`.
    pub fn count_asleep_wake(&mut self, team: TeamId) -> u32 {
        let count = self.asleep_wakes.entry(team).or_default();
        *count = count.saturating_add(1);
        *count
    }

    /// Clears the team's asleep wake-up count.
    pub fn clear_asleep_wakes(&mut self, team: &TeamId) {
        self.asleep_wakes.remove(team);
    }

    /// Steps already taken for this stuck member's stretch of sleep, zero when absent.
    #[must_use]
    pub fn stuck_wakes(&self, task: &TaskId) -> u32 {
        self.stuck_wakes.get(task).copied().unwrap_or(0)
    }

    /// Counts a step for a stuck member and returns the new count, saturating at `u32::MAX`.
    pub fn count_stuck_wake(&mut self, task: TaskId) -> u32 {
        let count = self.stuck_wakes.entry(task).or_default();
        *count = count.saturating_add(1);
        *count
    }

    /// Clears the member's count of steps.
    pub fn clear_stuck_wakes(&mut self, task: &TaskId) {
        self.stuck_wakes.remove(task);
    }

    /// Head-moved refusals for this team's pull request, zero when absent.
    #[must_use]
    pub fn head_moved(&self, team: &TeamId, pr: PrNumber) -> u32 {
        self.merges
            .get(team)
            .and_then(|merges| merges.get(&pr))
            .map_or(0, |merge| merge.head_moved)
    }

    /// Counts a head-moved refusal and returns the new count, saturating at `u32::MAX`.
    pub fn count_head_moved(&mut self, team: TeamId, pr: PrNumber) -> u32 {
        let merge = self.merges.entry(team).or_default().entry(pr).or_default();
        merge.head_moved = merge.head_moved.saturating_add(1);
        merge.head_moved
    }

    /// Clears head-moved refusals, preserving any human hold on the merge.
    pub fn clear_head_moved(&mut self, team: &TeamId, pr: PrNumber) {
        if let Some(merge) = self.merges.get_mut(team).and_then(|merges| merges.get_mut(&pr)) {
            merge.head_moved = 0;
        }
        self.prune_merge(team, pr);
    }

    /// Holds this team's pull request after GitHub refuses its merge.
    pub fn refuse_merge(&mut self, team: TeamId, pr: PrNumber) {
        self.merges.entry(team).or_default().entry(pr).or_default().refused = true;
    }

    /// Whether this team's pull request is held after a refused merge.
    #[must_use]
    pub fn is_refused(&self, team: &TeamId, pr: PrNumber) -> bool {
        self.merges
            .get(team)
            .and_then(|merges| merges.get(&pr))
            .is_some_and(|merge| merge.refused)
    }

    /// Clears the merge hold, preserving the head-moved refusal count.
    pub fn clear_refused(&mut self, team: &TeamId, pr: PrNumber) {
        if let Some(merge) = self.merges.get_mut(team).and_then(|merges| merges.get_mut(&pr)) {
            merge.refused = false;
        }
        self.prune_merge(team, pr);
    }

    /// Removes an empty merge record and its team map when it becomes empty too.
    fn prune_merge(&mut self, team: &TeamId, pr: PrNumber) {
        if let Some(merges) = self.merges.get_mut(team) {
            if merges.get(&pr).is_some_and(MergeRefusals::is_empty) {
                merges.remove(&pr);
            }
            if merges.is_empty() {
                self.merges.remove(team);
            }
        }
    }

    /// Drops every escalation owned by a removed team or one of its tasks.
    pub(super) fn remove_team(&mut self, team: &TeamId, tasks: &HashSet<TaskId>) {
        self.gate_sent_back.retain(|task, _| !tasks.contains(task));
        self.gate_held.retain(|task| !tasks.contains(task));
        self.split_refusals.retain(|task, _| !tasks.contains(task));
        self.stuck_wakes.retain(|task, _| !tasks.contains(task));
        self.asleep_wakes.remove(team);
        self.merges.remove(team);
    }
}

impl MergeRefusals {
    /// Whether both refusal causes have been cleared.
    fn is_empty(&self) -> bool {
        self.head_moved == 0 && !self.refused
    }
}

/// Reads nested merge maps and removes default records, including empty team maps.
fn read_merges<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<TeamId, BTreeMap<PrNumber, MergeRefusals>>, D::Error> {
    let mut teams = BTreeMap::<TeamId, BTreeMap<PrNumber, MergeRefusals>>::deserialize(deserializer)?;
    teams.retain(|_, merges| {
        merges.retain(|_, merge| !merge.is_empty());
        !merges.is_empty()
    });
    Ok(teams)
}
