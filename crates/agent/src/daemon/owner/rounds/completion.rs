//! Completion of a round survives unrelated message runs, but a later run for the round must finish again.

use agent_core::state::{Round, Run, RunEnd, RunState, Team};
use agent_core::status::RunOutcome;

use crate::daemon::pr::sent_back_at;

/// Whether the latest run for `round` since its item was last sent back reported DONE. Runs for other rounds do not
/// replace that report; a later run for this round that sleeps, fails or has not finished does.
pub(super) fn reported_done(team: &Team, round: &Round, runs: &[Run]) -> bool {
    let sent_back = round.item().and_then(|id| team.item(id)).and_then(sent_back_at);
    runs.iter()
        .rfind(|run| run.rounds().contains(round.id()) && sent_back.is_none_or(|at| run.started_at() >= at))
        .is_some_and(|run| {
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
