//! `agent notify`: a supervisor's notice to the human, filed by the daemon.

use std::io::Write;

use agent_core::protocol::{Command, NotifyRequest, Reply};

use super::control::{CLIENT, ControlError, unexpected};
use crate::client::Connection;

/// Asks the daemon to file `title` and `text` as a notification for the human, and prints who it says it is from.
///
/// # Errors
/// [`ControlError`] when the daemon refuses it (no `notify` permission, the bounds, the hourly limit) or cannot be
/// asked.
pub(crate) async fn notify(
    connection: &mut Connection,
    title: String,
    text: String,
    out: &mut impl Write,
) -> Result<(), ControlError> {
    let reply = connection
        .request(CLIENT, Command::Notify(NotifyRequest { title, text }))
        .await?;
    // Decode proposal replies from older daemons that still subject notices to agreement.
    if super::control::print_proposed(&reply, out).map_err(ControlError::Output)? {
        return Ok(());
    }
    let Reply::Notified { from } = reply else {
        return Err(unexpected(&reply));
    };
    writeln!(out, "Notified the human, from {from}").map_err(ControlError::Output)?;
    out.flush().map_err(ControlError::Output)
}
