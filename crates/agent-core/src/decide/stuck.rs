//! Whether a team member sleeps although the team does not: the sleep that [`asleep_step`] cannot see.
//!
//! [`asleep_step`] acts when every task of a team waits. Two members that wait for each other, or one that waits for a
//! teammate who is out, leave a team that looks busy as long as its lead or a third member works. [`stuck_step`] looks at
//! one member of such a team:
//!
//! 1. It is stuck when it is a member (not the lead, not a worker), waits, ended its last run with `STATUS: SLEEPING`,
//!    has an item in progress or being fixed, waits for no investigation and no delegation, has been quiet for as long as
//!    a team may sleep, and its team is not asleep as a whole (then the team watch acts and nobody is told twice).
//! 2. A stuck member is woken with the state of the crew; when that did not help, its lead is told; when that did not help
//!    either, the human is told. The count of the steps taken is the caller's: it clears it when the member's run ends
//!    with anything but `SLEEPING` or when its item is no longer in progress or being fixed.

use std::time::Duration;

use super::asleep::{AsleepStep, Team, asleep_step};
use crate::kinds::Role;
use crate::state::RunEnd;
use crate::status::{RunOutcome, TaskStatus};

/// What is known of one member of a team at one look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sleeper<'a> {
    /// The role of the member's task; only a [`Role::Member`] can be stuck.
    pub role: Role,
    /// The status of the member's task.
    pub status: TaskStatus,
    /// How the member's last run ended; `None` when it never ran.
    pub last_run: Option<&'a RunEnd>,
    /// Whether the member is the assignee of an item in progress or being fixed.
    pub has_item: bool,
    /// Whether the member has an investigation of its own that is not over.
    pub open_investigation: bool,
    /// Whether the member has a delegation to a worker that is not over.
    pub open_delegation: bool,
    /// How long ago the member's last run ended.
    pub quiet_for: Duration,
    /// How many steps were already taken for this member's stretch of sleep. The first two steps need `team.may_sleep` of
    /// quiet since the member's last run ended, the human one more.
    pub steps_taken: u32,
    /// The member's team at the same look, for the whole-team watch to take precedence; its `may_sleep`
    /// (`[watchdog] asleep_minutes`) is how long a task may sleep before it is acted on.
    pub team: Team<'a>,
}

/// What the harness does about a member that sleeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StuckStep {
    /// Nothing: the member is not stuck, or is not yet stuck for long enough.
    Nothing,
    /// The member is told how the crew stands and that it must not wait.
    WakeMember,
    /// The member's lead is told that the member is stuck.
    TellLead,
    /// The human is told that the member is stuck.
    TellHuman,
}

/// What the harness does about `sleeper`.
#[must_use]
pub fn stuck_step(sleeper: &Sleeper<'_>) -> StuckStep {
    if !is_stuck(sleeper) {
        return StuckStep::Nothing;
    }
    // The member's run ends again when it is woken, so the second step needs one limit of quiet since then. Telling the
    // lead does not wake the member: the human is told one more limit later, when the lead had time to act.
    let may_sleep = sleeper.team.may_sleep;
    match sleeper.steps_taken {
        0 => StuckStep::WakeMember,
        1 => StuckStep::TellLead,
        // The human is told at every look from then on; announcing it once is the caller's.
        _ if sleeper.quiet_for >= may_sleep.saturating_mul(2) => StuckStep::TellHuman,
        _ => StuckStep::Nothing,
    }
}

/// Whether `sleeper` has slept on its unfinished item, on its own, for as long as a task may.
fn is_stuck(sleeper: &Sleeper<'_>) -> bool {
    let went_to_sleep = matches!(
        sleeper.last_run,
        Some(RunEnd::Reported {
            outcome: RunOutcome::Sleeping
        })
    );
    sleeper.role == Role::Member
        && sleeper.status == TaskStatus::Waiting
        && went_to_sleep
        && sleeper.has_item
        && !sleeper.open_investigation
        && !sleeper.open_delegation
        && sleeper.quiet_for >= sleeper.team.may_sleep
        && asleep_step(&sleeper.team) == AsleepStep::Nothing
}

#[cfg(test)]
mod tests;
