//! `agent restart-check`: prints what a restart of the daemon would cut now, one line for each thing, and exits 75 when
//! there is anything, so that a script can wait for a safe moment and try again.

use std::io::Write;
use std::process::ExitCode;

use agent_core::decide::restart::RestartBlocker;
use agent_core::decide::wait::Obligation;
use agent_core::protocol::{Command, Reply};

use super::control::{CLIENT, ControlError, unexpected};
use crate::client::Connection;

/// The exit status when a restart would cut something: `EX_TEMPFAIL`, "try again later".
pub(crate) const BLOCKED: u8 = 75;

/// Asks the daemon what a restart would cut, prints it, and gives the exit status: success when nothing would be cut,
/// [`BLOCKED`] otherwise.
///
/// # Errors
/// [`ControlError`] when the daemon cannot be asked or answers with another reply, and when the output cannot be
/// written.
pub(crate) async fn restart_check(connection: &mut Connection, out: &mut impl Write) -> Result<ExitCode, ControlError> {
    let reply = connection.request(CLIENT, Command::RestartCheck).await?;
    let Reply::RestartCheck { blockers } = reply else {
        return Err(unexpected(&reply));
    };
    if blockers.is_empty() {
        writeln!(out, "nothing would be cut").map_err(ControlError::Output)?;
        out.flush().map_err(ControlError::Output)?;
        return Ok(ExitCode::SUCCESS);
    }
    for blocker in &blockers {
        writeln!(out, "{}", line(blocker)).map_err(ControlError::Output)?;
    }
    out.flush().map_err(ControlError::Output)?;
    Ok(ExitCode::from(BLOCKED))
}

/// The line that tells one blocker: what it is, and what it would cut.
pub(crate) fn line(blocker: &RestartBlocker) -> String {
    match blocker {
        RestartBlocker::Run { task } => format!("{task}  a run is in progress"),
        RestartBlocker::PoolWorker { worker, team } => format!("{worker}  a pool worker serves {team}"),
        RestartBlocker::Harness { round, obligation } => format!("{round}  the harness owes {}", owed(*obligation)),
        RestartBlocker::StageJob { round } => format!("{round}  a stage check is queued or running"),
    }
}

/// What the harness owes, as a line of `restart-check` says it.
fn owed(obligation: Obligation) -> String {
    match obligation {
        Obligation::Gate => "a gate".to_owned(),
        Obligation::Merge => "a merge".to_owned(),
        Obligation::LeadPullRequest { pr } => format!("the merge of pull request #{pr}"),
        Obligation::Worker => "the answer of a pool worker".to_owned(),
        Obligation::FreeInvestigator => "a free investigator".to_owned(),
        Obligation::FreeSecurityChecker => "a free security checker".to_owned(),
        Obligation::Security => "a security check".to_owned(),
        Obligation::QueuedRun => "a run to start".to_owned(),
        // A round that waits for another owner is never a harness blocker, so these words only keep the match whole.
        Obligation::Review | Obligation::SecondOpinion | Obligation::Human | Obligation::LeadCorrection => {
            "a step that is not the harness's".to_owned()
        }
    }
}

#[cfg(test)]
mod tests;
