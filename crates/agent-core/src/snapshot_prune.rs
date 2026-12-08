//! Which snapshots of a round the daemon removes: the older ones of a task beyond the newest `[snapshot] keep`, or all
//! of them when the round was merged. The decision is pure; the references it names are removed by the runtime.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use crate::ids::{RoundId, TaskId};
use crate::state::Timestamp;

#[cfg(test)]
mod tests;

/// A numbered snapshot of a task in one round: the reference `refs/agents/snapshots/<round>/<task>/<number>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HeldSnapshot {
    /// The task whose worktree the snapshot keeps.
    pub task: TaskId,
    /// The number of the snapshot among those of its task, counted from 1; a higher number is a newer snapshot.
    pub number: u32,
}

/// Why snapshots were removed.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumString, strum::IntoStaticStr, strum::VariantArray,
)]
#[strum(serialize_all = "snake_case")]
pub enum PruneReason {
    /// A new snapshot of the task was taken and the older ones were beyond `[snapshot] keep`.
    BeyondKeep,
    /// The round was merged.
    RoundMerged,
    /// The round had been merged before this version removed the snapshots of merged rounds; found at the start.
    MergedEarlier,
}

/// What the history keeps of a prune: the snapshots of one task in one round that were removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotPrune {
    /// The round the snapshots were kept under.
    pub round: RoundId,
    /// The task whose snapshots they were.
    pub task: TaskId,
    /// When they were removed.
    pub at: Timestamp,
    /// The numbers of the removed snapshots, oldest first; never empty.
    pub numbers: Vec<u32>,
    /// Why they were removed.
    pub reason: PruneReason,
}

/// How many snapshots of a task the history knows: those whose reference stays and those a prune removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SnapshotCounts {
    /// The snapshots no prune has removed.
    pub kept: u32,
    /// The snapshots a prune has removed; their rows stay in the history.
    pub pruned: u32,
}

/// How much of a round's snapshots stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retention {
    /// The newest this many of each task stay; the round goes on.
    Newest(NonZeroU32),
    /// None stays: the round was merged.
    Nothing,
}

/// The snapshots among `held` that are removed under `retention`, by task and then by number. A snapshot in `in_use` — one
/// a briefing was built from and the agent has not been told of — stays under [`Retention::Newest`] whatever its age;
/// under [`Retention::Nothing`] the round is over and nothing is in use.
#[must_use]
pub fn snapshots_to_remove(held: &[HeldSnapshot], retention: Retention, in_use: &[HeldSnapshot]) -> Vec<HeldSnapshot> {
    let mut by_task: BTreeMap<&TaskId, BTreeSet<u32>> = BTreeMap::new();
    for snapshot in held {
        by_task.entry(&snapshot.task).or_default().insert(snapshot.number);
    }
    let mut removed = Vec::new();
    for (task, numbers) in by_task {
        let beyond = match retention {
            Retention::Nothing => numbers.len(),
            // A bound that does not fit `usize` is more than any task holds: nothing goes.
            Retention::Newest(keep) => usize::try_from(keep.get()).map_or(0, |keep| numbers.len().saturating_sub(keep)),
        };
        for number in numbers.into_iter().take(beyond) {
            let snapshot = HeldSnapshot {
                task: task.clone(),
                number,
            };
            if retention == Retention::Nothing || !in_use.contains(&snapshot) {
                removed.push(snapshot);
            }
        }
    }
    removed
}
