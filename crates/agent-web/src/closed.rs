//! Whether a team is closed: its work is over, by the rule the daemon uses to finish a team.

use agent_core::state::{ItemPhase, Member, RunEnd, RunState, Team};
use agent_core::status::{RunOutcome, TaskStatus};

/// Whether the work of `team` is over and no member will act again without being asked. The rule is the daemon's
/// `is_finished` with one difference: a member that waits for a message is not at rest here, so a waiting team
/// stays open.
pub(crate) fn is_closed(team: &Team) -> bool {
    let items_done = team
        .items()
        .iter()
        .all(|progress| matches!(progress.phase(), ItemPhase::Done { .. }));
    // A list without items is one piece of work for the lead: it is over when the lead says so.
    let lead_done = !team.items().is_empty() || lead_said_done(team);
    items_done && lead_done && team.crew().roster().into_iter().all(|(_, member)| settled(member))
}

/// Whether the lead's last run ended with `DONE`. The lead is the first member of the roster.
fn lead_said_done(team: &Team) -> bool {
    let roster = team.crew().roster();
    let Some((_, lead)) = roster.first() else {
        return false;
    };
    lead.runs().last().is_some_and(|run| {
        matches!(
            run.state(),
            RunState::Ended {
                end: RunEnd::Reported {
                    outcome: RunOutcome::Done
                },
                ..
            }
        )
    })
}

/// Whether `member` is over: done, stopped or failed. A waiting member is not, because its task may be woken again.
fn settled(member: &Member) -> bool {
    status_is_over(member.status())
}

/// Whether a task in `status` is over: done, stopped or failed. A waiting task is not, because it may be woken again.
pub(crate) fn status_is_over(status: TaskStatus) -> bool {
    matches!(status, TaskStatus::Done | TaskStatus::Stopped | TaskStatus::Failed)
}

#[cfg(test)]
mod tests;
