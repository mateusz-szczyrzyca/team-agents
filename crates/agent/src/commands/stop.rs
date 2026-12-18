//! `agent stop`: stop a task or a team.

use std::io::Write;

use agent_core::protocol::{Command, ControlRequest, Target};

use super::control::{CLIENT, ControlError, print_reached};
use crate::client::Connection;

/// Asks the daemon to stop `target` and prints the tasks it reached, or the acknowledgement of a worker's stop.
///
/// # Errors
/// [`ControlError`].
pub(crate) async fn stop(
    connection: &mut Connection,
    target: Target,
    out: &mut impl Write,
) -> Result<(), ControlError> {
    let reply = connection
        .request_split(CLIENT, Command::Stop(ControlRequest { target }))
        .await?;
    if let Some(acknowledgement) = connection.split_acknowledgement() {
        writeln!(out, "{acknowledgement}").map_err(ControlError::Output)?;
        out.flush().map_err(ControlError::Output)?;
        return Ok(());
    }
    print_reached(reply, "Stopped", out)
}

#[cfg(test)]
mod tests;
