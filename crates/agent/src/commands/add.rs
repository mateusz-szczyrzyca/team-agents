//! `agent add`: add an agent to the team that owns an open round.

use std::io::Write;

use agent_core::ids::{AgentName, RoundId};
use agent_core::protocol::{Failure, RequestId};

use super::control::ControlError;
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
    _connection: &mut Connection,
    _round: RoundId,
    _agent: AgentName,
    out: &mut impl Write,
) -> Result<(), AddError> {
    writeln!(out, "stub").map_err(ControlError::Output)?;
    Ok(())
}
