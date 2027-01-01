//! Validated room commands and plain-text paged output.
use super::control::{self, ControlError};
use crate::client::Connection;
use agent_core::ids::RoomRequestId;
use agent_core::protocol::{Command, Reply, RoomRequest};
use agent_core::state::{InvalidRoomText, RoomId, RoomKind};
use agent_runtime::room_request_id;
use clap::{Args, Subcommand};
use std::io::Write;

/// The arguments of `agent room`.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct RoomArgs {
    /// Read entries after this ID.
    #[arg(long)]
    since: Option<RoomId>,
    /// Keep polling for later entries.
    #[arg(long)]
    pub(crate) follow: bool,
    /// An authenticated supervisor's write operation.
    #[command(subcommand)]
    action: Option<RoomAction>,
}
/// Supervisor-only operations.
#[derive(Debug, Subcommand)]
enum RoomAction {
    /// Posts quoted text as the authenticated supervisor.
    Post {
        /// The message, at most 16 KiB.
        text: String,
        /// The entry being answered.
        #[arg(long)]
        reply_to: Option<RoomId>,
        /// The request id of this post: a repeat with the same id writes no second entry.
        #[arg(long)]
        request: Option<RoomRequestId>,
    },
    /// Passes the current part of a turn.
    Pass {
        /// The reason, at most 16 KiB.
        reason: String,
    },
}
/// Why command-line room input was refused.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RoomInputError {
    /// A carrying credential cannot be represented in the command protocol.
    #[error("room credential is not valid UTF-8")]
    CredentialEncoding,
    /// Text exceeded the byte limit.
    #[error(transparent)]
    Text(#[from] InvalidRoomText),
    /// A named recipient was not a valid supervisor identifier.
    #[error(transparent)]
    Name(#[from] agent_core::ids::InvalidName),
    /// The invocation lacks a message or target.
    #[error("room input needs quoted text, optionally preceded by a supervisor name")]
    Syntax,
}
/// Whether reading ends after the available pages.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ReadMode {
    /// Print available entries and return.
    Once,
    /// Poll for later entries until interrupted or disconnected.
    Follow,
}

/// Why a room command failed beyond its input.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RoomError {
    /// The post did not answer within the deadline: the daemon may still write it, so the same
    /// request id may be sent again without writing a second entry.
    #[error(
        "Not confirmed yet: the daemon is busy and may still write it. Check the room before you send it again; sending it again cannot write it twice. ({request})"
    )]
    NotConfirmed {
        /// The request id the post was sent with.
        request: RoomRequestId,
    },
}
impl RoomError {
    /// The exit status of a request that is refused for now: `EX_TEMPFAIL`, 75.
    pub(crate) const REFUSED_TEMPORARY: u8 = 75;

    /// The CLI exit status: 75 for a post whose answer was not confirmed.
    pub(crate) const fn exit_code(&self) -> u8 {
        match self {
            Self::NotConfirmed { .. } => Self::REFUSED_TEMPORARY,
        }
    }
}
impl RoomArgs {
    /// Validates text before connecting to the daemon.
    ///
    /// # Errors
    /// Returns [`RoomInputError::Text`] for text over 16 KiB.
    pub(crate) fn request(self) -> Result<RoomRequest, RoomInputError> {
        match self.action {
            None => Ok(RoomRequest::Read { since: self.since }),
            Some(RoomAction::Post {
                text,
                reply_to,
                request,
            }) => Ok(RoomRequest::Post {
                text: text.try_into()?,
                reply_to,
                request: Some(request.unwrap_or_else(room_request_id::fresh)),
            }),
            Some(RoomAction::Pass { reason }) => Ok(RoomRequest::Pass {
                reason: reason.try_into()?,
            }),
        }
    }
}
/// Parses the human's optional recipient and quoted message.
///
/// # Errors
/// Returns [`RoomInputError`] for an invalid name, text or argument count.
pub(crate) fn human(parts: &[String]) -> Result<RoomRequest, RoomInputError> {
    let (supervisor, text) = match parts {
        [text] => (None, text),
        [name, text] => (Some(name.parse()?), text),
        _ => return Err(RoomInputError::Syntax),
    };
    Ok(RoomRequest::Say {
        supervisor,
        text: text.clone().try_into()?,
        reply_to: None,
        request: None,
    })
}
/// Sends a room operation and prints the room as plain text.
///
/// # Errors
/// Returns [`ControlError`] on connection, refusal, protocol or output failure.
pub(crate) async fn run(
    connection: &mut Connection,
    request: RoomRequest,
    mode: ReadMode,
    out: &mut impl Write,
) -> Result<(), ControlError> {
    let RoomRequest::Read { mut since } = request else {
        return control::applied(connection, Command::Room(request), "", out).await;
    };
    loop {
        let reply = connection
            .request(
                control::CLIENT,
                Command::Room(RoomRequest::Read { since: since.clone() }),
            )
            .await?;
        let Reply::Room { entries, more } = reply else {
            return Err(control::unexpected(&reply));
        };
        for entry in entries {
            let kind = match entry.kind {
                RoomKind::Message => "message",
                RoomKind::Action => "action",
                RoomKind::Turn => "turn",
            };
            writeln!(out, "{} {} {} {kind}", entry.id, entry.at, String::from(entry.from))
                .map_err(ControlError::Output)?;
            writeln!(out, "{}", entry.text.as_str()).map_err(ControlError::Output)?;
            since = Some(entry.id);
        }
        out.flush().map_err(ControlError::Output)?;
        if more {
            continue;
        }
        match mode {
            ReadMode::Once => return Ok(()),
            ReadMode::Follow => tokio::time::sleep(std::time::Duration::from_secs(1)).await,
        }
    }
}

/// The request id of a post, used to report a timed-out answer under the id it was sent with.
pub(crate) fn post_request_id(request: &RoomRequest) -> Option<&RoomRequestId> {
    match request {
        RoomRequest::Post {
            request: Some(request), ..
        }
        | RoomRequest::CarriedPost {
            request: Some(request), ..
        } => Some(request),
        RoomRequest::Post { request: None, .. }
        | RoomRequest::CarriedPost { request: None, .. }
        | RoomRequest::HostAction { .. }
        | RoomRequest::PollTurn { .. }
        | RoomRequest::StartTurn { .. }
        | RoomRequest::Read { .. }
        | RoomRequest::Say { .. }
        | RoomRequest::Pass { .. }
        | RoomRequest::CarriedPass { .. } => None,
    }
}

/// Attaches the carrying run's environment credential to completion operations.
///
/// # Errors
/// Returns [`RoomInputError::CredentialEncoding`] for a non-UTF-8 credential.
pub(crate) fn with_turn(
    request: RoomRequest,
    credential: Option<&std::ffi::OsStr>,
) -> Result<RoomRequest, RoomInputError> {
    let Some(credential) = credential else {
        return Ok(request);
    };
    let credential = agent_core::protocol::ControlToken::new(
        credential
            .to_str()
            .ok_or(RoomInputError::CredentialEncoding)?
            .to_owned(),
    );
    Ok(match request {
        RoomRequest::Post {
            text,
            reply_to,
            request,
        } => RoomRequest::CarriedPost {
            text,
            reply_to,
            turn: credential,
            request,
        },
        RoomRequest::Pass { reason } => RoomRequest::CarriedPass {
            reason,
            turn: credential,
        },
        other @ (RoomRequest::HostAction { .. }
        | RoomRequest::PollTurn { .. }
        | RoomRequest::StartTurn { .. }
        | RoomRequest::Read { .. }
        | RoomRequest::Say { .. }
        | RoomRequest::CarriedPost { .. }
        | RoomRequest::CarriedPass { .. }) => other,
    })
}
#[cfg(test)]
mod tests;
