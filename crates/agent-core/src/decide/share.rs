//! What to do with each share at one look of the team: open, give, remind, return, requeue or drop.

use std::collections::HashSet;

use crate::config::Minutes;
use crate::ids::{AgentName, ItemId, TaskId};
use crate::kinds::Role;
use crate::state::{
    IdleCause, ItemPhase, ItemProgress, Member, ReturnReason, ShareRecord, ShareState, StopCause, Team, Timestamp,
};
use crate::status::TaskStatus;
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
pub fn share_steps(team: &Team, refused: &[AgentName], period: Option<Minutes>, now: Timestamp) -> Vec<ShareStep> {
    let mut steps = Vec::new();

    // 1. An item InProgress or Fixing whose shares have no records -> Open.
    for item in team.items() {
        if matches!(item.phase(), ItemPhase::InProgress { .. } | ItemPhase::Fixing { .. })
            && !team.task_list().list().shares(item.id()).is_empty()
            && !team.shares().iter().any(|share| share.id().item() == item.id())
        {
            steps.push(ShareStep::Open { item: item.id() });
        }
    }

    let mut assigned_in_look = HashSet::new();

    for share in team.shares() {
        match share.state() {
            ShareState::Waiting { since } => {
                let item = team.items().iter().find(|i| i.id() == share.id().item());
                let is_working =
                    item.is_some_and(|i| matches!(i.phase(), ItemPhase::InProgress { .. } | ItemPhase::Fixing { .. }));

                // 2. Waiting while its item is not InProgress or Fixing -> Drop.
                if !is_working {
                    steps.push(ShareStep::Drop { id: share.id() });
                    continue;
                }

                let elapsed_secs = (now.as_utc() - since.as_utc()).whole_seconds();
                let timed_out = period.is_some_and(|p| elapsed_secs >= period_seconds(p));

                // 5. Waiting for at least one period -> Return { NoFreeMember }.
                if timed_out {
                    steps.push(ShareStep::Return {
                        id: share.id(),
                        why: ReturnReason::NoFreeMember,
                    });
                    continue;
                }

                // 6. Waiting with a free member (D2) -> Give, members taken in roster order, one share each.
                let next_free = team.crew().roster().into_iter().find(|(role, member)| {
                    *role == Role::Member
                        && is_free_member(member, team, refused)
                        && !has_open_share(member.agent().name(), team.shares())
                        && !assigned_in_look.contains(member.agent().name())
                });

                if let Some((_, member)) = next_free {
                    assigned_in_look.insert(member.agent().name());
                    steps.push(ShareStep::Give {
                        id: share.id(),
                        to: member.agent().agent_name(),
                        task: member.task().clone(),
                    });
                }
            }
            ShareState::Given { task, at, reminded, .. } => {
                let member_failed_or_stopped = team
                    .find(task)
                    .is_some_and(|(_, member)| matches!(member.status(), TaskStatus::Failed | TaskStatus::Stopped));

                // 3. Given to a member whose task is Failed or Stopped -> Requeue.
                if member_failed_or_stopped {
                    steps.push(ShareStep::Requeue { id: share.id() });
                    continue;
                }

                if let Some(p) = period {
                    let elapsed_secs = (now.as_utc() - at.as_utc()).whole_seconds();
                    let one_period = period_seconds(p);

                    // 4. Given for at least two periods -> Return { NotAnswered }; at least one period and not reminded -> Remind.
                    if elapsed_secs >= one_period.saturating_mul(2) {
                        steps.push(ShareStep::Return {
                            id: share.id(),
                            why: ReturnReason::NotAnswered,
                        });
                    } else if elapsed_secs >= one_period && !reminded {
                        steps.push(ShareStep::Remind { id: share.id() });
                    }
                }
            }
            ShareState::Answered { .. } | ShareState::Returned { .. } | ShareState::Dropped { .. } => {}
        }
    }

    steps
}

/// The length of share answer period `period` in whole seconds. A period of whole minutes cannot overflow `i64`
/// seconds, so the saturating fallback is never taken in practice; it only keeps the conversion total.
fn period_seconds(period: Minutes) -> i64 {
    i64::try_from(period.as_duration().as_secs()).unwrap_or(i64::MAX)
}

/// Whether `member` is free to take work: its status is [`TaskStatus::Queued`] or [`TaskStatus::Waiting`],
/// or it was stopped by the harness outside an open round. It holds no item in progress or being fixed,
/// and its provider has not refused it. Other stopped members are not free.
#[must_use]
pub fn is_free_member(member: &Member, team: &Team, refused: &[AgentName]) -> bool {
    (matches!(member.status(), TaskStatus::Queued | TaskStatus::Waiting)
        || (member.status() == TaskStatus::Stopped
            && member.idle() == Some(IdleCause::Stopped(StopCause::OutsideRound))))
        && !is_busy_with_item(member.agent().name(), team.items())
        && !refused.iter().any(|name| name.as_str() == member.agent().name())
}

/// Whether an agent with `name` is the assignee of an item in progress or being fixed.
#[must_use]
fn is_busy_with_item(name: &str, items: &[ItemProgress]) -> bool {
    items.iter().any(|item| match item.phase() {
        ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => assignee.as_str() == name,
        ItemPhase::Pending | ItemPhase::InReview { .. } | ItemPhase::Approved { .. } | ItemPhase::Done { .. } => false,
    })
}

/// Whether member `name` holds an open share (in state [`ShareState::Given`]).
#[must_use]
fn has_open_share(name: &str, shares: &[ShareRecord]) -> bool {
    shares.iter().any(|share| match share.state() {
        ShareState::Given { to, .. } => to.as_str() == name,
        ShareState::Waiting { .. }
        | ShareState::Answered { .. }
        | ShareState::Returned { .. }
        | ShareState::Dropped { .. } => false,
    })
}

pub mod answer;

#[cfg(test)]
mod tests;
