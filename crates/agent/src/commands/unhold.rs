//! `agent unhold <agent|account>`: asks the daemon to lift the hold a provider put on an agent, or on every agent of an
//! account, and prints what it lifted.

use std::io::Write;

use agent_core::ids::AgentName;
use agent_core::protocol::{Command, Reply, UnholdRequest};

use super::control::{CLIENT, ControlError, unexpected};
use crate::client::Connection;

#[cfg(test)]
mod tests;

/// Sends the lifting of the holds of `name` and prints the agents that were held, or that none was.
///
/// # Errors
/// [`ControlError`].
pub(crate) async fn unhold(
    connection: &mut Connection,
    name: AgentName,
    out: &mut impl Write,
) -> Result<(), ControlError> {
    let reply = connection
        .request(CLIENT, Command::Unhold(UnholdRequest { name: name.clone() }))
        .await?;
    let Reply::Unheld {
        agents,
        account_pause_ended,
    } = reply
    else {
        return Err(unexpected(&reply));
    };
    write!(out, "{}", unheld_text(&name, &agents, account_pause_ended)).map_err(ControlError::Output)?;
    out.flush().map_err(ControlError::Output)
}

/// What `agent unhold` prints: a line for each agent whose hold was lifted, one for an ended account pause, and a line
/// saying nothing was held when neither.
pub(crate) fn unheld_text(name: &AgentName, agents: &[AgentName], account_pause_ended: bool) -> String {
    let mut lines: Vec<String> = agents
        .iter()
        .map(|agent| format!("lifted the provider hold of {agent}: it takes new runs again\n"))
        .collect();
    if account_pause_ended {
        lines.push(format!("ended the pause of account {name}\n"));
    }
    if lines.is_empty() {
        lines.push(format!("{name} was not held by its provider: nothing to lift\n"));
    }
    lines.concat()
}
