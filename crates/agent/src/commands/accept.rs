//! `agent accept <team>`: asks the daemon to close an accepting team as done and prints the team it closed.

use std::io::Write;

use agent_core::ids::TeamId;
use agent_core::protocol::{AcceptRequest, Command, Reply};

use super::control::{CLIENT, ControlError, unexpected};
use crate::client::Connection;

/// Sends the acceptance of `team` and prints that it is done.
///
/// # Errors
/// [`ControlError`].
pub(crate) async fn accept(
    connection: &mut Connection,
    team: TeamId,
    out: &mut impl Write,
) -> Result<(), ControlError> {
    let reply = connection
        .request(CLIENT, Command::Accept(AcceptRequest { team }))
        .await?;
    if super::control::print_proposed(&reply, out).map_err(ControlError::Output)? {
        return Ok(());
    }
    let Reply::Accepted { team } = reply else {
        return Err(unexpected(&reply));
    };
    writeln!(out, "accepted {team}: done").map_err(ControlError::Output)?;
    out.flush().map_err(ControlError::Output)
}
