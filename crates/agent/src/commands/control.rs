//! What `agent stop`, `pause`, `unpause` and `resume` have in common: one request for a task or a team, and the tasks it
//! reached printed.

use std::io::{self, Write};

use agent_core::protocol::{Client, Command, Reply};

use super::status::kind_of;
use crate::client::{ClientError, Connection};

/// Why a control failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ControlError {
    /// The daemon could not be asked, or refused.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// The daemon answered with something else than the tasks it reached.
    #[error("the daemon answered with {kind}, not with the tasks it reached")]
    UnexpectedReply {
        /// What it answered.
        kind: &'static str,
    },
    /// The output cannot be written.
    #[error("cannot write what the daemon did")]
    Output(#[source] io::Error),
}

/// Sends `command` and prints a line for each task the daemon reached, started by `verb`.
///
/// # Errors
/// [`ControlError`].
pub(super) async fn applied(
    connection: &mut Connection,
    command: Command,
    verb: &str,
    out: &mut impl Write,
) -> Result<(), ControlError> {
    let reply = connection.request(CLIENT, command).await?;
    print_reached(reply, verb, out)
}

/// Prints a line, started by `verb`, for each task the reply says the command reached, then one for each task it says
/// was stopped again because it has no open round.
///
/// # Errors
/// [`ControlError`].
pub(super) fn print_reached(reply: Reply, verb: &str, out: &mut impl Write) -> Result<(), ControlError> {
    if print_proposed(&reply, out).map_err(ControlError::Output)? {
        return Ok(());
    }
    let (tasks, outside) = match reply {
        Reply::Applied { tasks, .. } => (tasks, Vec::new()),
        Reply::ResumedOutsideRound { tasks, outside } => (tasks, outside),
        other => return Err(unexpected(&other)),
    };
    for task in tasks {
        writeln!(out, "{verb} {task}").map_err(ControlError::Output)?;
    }
    for task in outside {
        writeln!(out, "task {task} has no open round: it was stopped again").map_err(ControlError::Output)?;
    }
    out.flush().map_err(ControlError::Output)
}

/// Prints an acknowledgement when the daemon retained a proposal.
///
/// # Errors
/// Returns the output error if writing or flushing the acknowledgement fails.
pub(super) fn print_proposed(reply: &Reply, out: &mut impl Write) -> io::Result<bool> {
    let Reply::Proposed { id } = reply else {
        return Ok(false);
    };
    writeln!(out, "proposed {id}, waits for agreement")?;
    out.flush()?;
    Ok(true)
}

/// The kind of the reply, for [`ControlError::UnexpectedReply`].
pub(super) const fn unexpected(reply: &Reply) -> ControlError {
    ControlError::UnexpectedReply { kind: kind_of(reply) }
}

/// The client the command line is.
pub(super) const CLIENT: Client = Client::Cli;

#[cfg(test)]
mod proposal_io_tests;

#[cfg(test)]
mod tests;
