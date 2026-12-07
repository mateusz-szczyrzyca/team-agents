//! Which snapshots of a round the daemon removes: the older ones of a task beyond the newest `[snapshot] keep`, or all
//! of them when the round was merged. The decision is pure; the references it names are removed by the runtime.

use std::num::NonZeroU32;

use crate::ids::TaskId;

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
    let _ = (held, retention, in_use);
    Vec::new()
}
