//! `agent add`: add an agent to the team that owns an open round.

use std::io::Write;

use agent_core::ids::{AgentName, RoundId};
use agent_core::protocol::{AddRequest, Command, Failure, Reply, RequestId};

use super::control::{CLIENT, ControlError, unexpected};
use crate::client::{ClientError, Connection};

/// Why an add command could not complete.
#[derive(Debug, thiserror::Error)]
pub(crate) enum AddError {
    /// The socket failed or sent an unreadable response.
    #[error(transparent)]
    Client(ClientError),
    /// The daemon refused the requested addition.
    #[error("{}", .0.message)]
    Refused(Failure),
    /// An older decoder rejected the add protocol before reading its request ID.
    #[error("the daemon does not know add; restart it with this version")]
    OlderDaemon,
    /// The reply was unexpected or output could not be written.
    #[error(transparent)]
    Control(#[from] ControlError),
}

impl From<ClientError> for AddError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Refused(failure) => Self::Refused(failure),
            ClientError::WrongAnswer {
                found: RequestId(0), ..
            } => Self::OlderDaemon,
            other => Self::Client(other),
        }
    }
}

/// Asks the daemon to add `agent` to the team that owns `round`.
///
/// # Errors
/// [`AddError`].
pub(crate) async fn add(
    connection: &mut Connection,
    round: RoundId,
    agent: AgentName,
    out: &mut impl Write,
) -> Result<(), AddError> {
    let reply = connection
        .request_swap(
            CLIENT,
            Command::Add(AddRequest {
                round: round.clone(),
                agent: agent.clone(),
            }),
        )
        .await?;
    if super::control::print_proposed(&reply, out).map_err(ControlError::Output)? {
        return Ok(());
    }
    let Reply::Added {
        team,
        task,
        round: reply_round,
        became_coordinator,
        lead,
    } = reply
    else {
        return Err(unexpected(&reply).into());
    };

    let coordinator = if became_coordinator {
        format!("; {lead} now coordinates")
    } else {
        String::new()
    };
    writeln!(out, "{agent} joined {team} as {task} ({reply_round}{coordinator})").map_err(ControlError::Output)?;
    out.flush().map_err(ControlError::Output)?;
    Ok(())
}
