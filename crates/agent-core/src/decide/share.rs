//! What to do with each share at one look of the team: open, give, remind, return, requeue or drop.

use crate::config::Minutes;
use crate::ids::{AgentName, ItemId, TaskId};
use crate::state::{Member, ReturnReason, Team, Timestamp};
use crate::task_list::ShareId;

/// What the harness does with a share of a team.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareStep {
    /// Opens the shares of `item`, which has no records yet.
    Open {
        /// The item whose shares are opened.
        item: ItemId,
    },
    /// Gives waiting share `id` to member `to` in task `task`.
    Give {
        /// The share to give.
        id: ShareId,
        /// The member to give the share to.
        to: AgentName,
        /// The member's task.
        task: TaskId,
    },
    /// Reminds member holding share `id` after one period.
    Remind {
        /// The share to remind about.
        id: ShareId,
    },
    /// Returns share `id` to the holder of its item for `why`.
    Return {
        /// The share to return.
        id: ShareId,
        /// Why the share was returned.
        why: ReturnReason,
    },
    /// Requeues share `id` because its holding member failed or stopped.
    Requeue {
        /// The share to requeue.
        id: ShareId,
    },
    /// Drops waiting share `id` because its item is no longer in progress or fixing.
    Drop {
        /// The share to drop.
        id: ShareId,
    },
}

/// Decides what steps to take for each share of `team` at `now`.
///
/// `refused` contains agents whose provider refused them; `period` is the share answer timeout, or `None` if disabled.
#[must_use]
pub fn share_steps(_team: &Team, _refused: &[AgentName], _period: Option<Minutes>, _now: Timestamp) -> Vec<ShareStep> {
    Vec::new()
}

/// Whether `member` is free to take work: its status is queued or waiting, it holds no item in progress or fixing,
/// and its provider has not refused it.
#[must_use]
pub fn is_free_member(_member: &Member, _team: &Team, _refused: &[AgentName]) -> bool {
    false
}

#[cfg(test)]
mod tests;
