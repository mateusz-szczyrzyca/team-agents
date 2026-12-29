//! A round's DONE remains valid until its item is sent back to its holder.

use agent_core::state::{Round, Run, RunEnd, RunState, Team};
use agent_core::status::RunOutcome;

use crate::daemon::pr::sent_back_at;

/// Whether a run for `round` reported DONE since its item was last sent back. Later runs do not replace that report;
/// only a send-back asks the holder for a new DONE.
pub(super) fn reported_done(team: &Team, round: &Round, runs: &[Run]) -> bool {
    let sent_back = round.item().and_then(|id| team.item(id)).and_then(sent_back_at);
    runs.iter().any(|run| {
        run.rounds().contains(round.id())
            && sent_back.is_none_or(|at| run.started_at() >= at)
            && matches!(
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
