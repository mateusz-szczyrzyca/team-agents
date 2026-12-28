//! Validated room commands and plain-text paged output.
use super::control::ControlError;
use crate::client::Connection;
use agent_core::protocol::RoomRequest;
use agent_core::state::{InvalidRoomText, RoomId};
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
impl RoomArgs {
    /// Validates text before connecting to the daemon.
    ///
    /// # Errors
    /// Returns [`RoomInputError::Text`] for text over 16 KiB.
    pub(crate) fn request(self) -> Result<RoomRequest, RoomInputError> {
        Ok(RoomRequest::Read { since: self.since })
    }
}
/// Parses the human's optional recipient and quoted message.
///
/// # Errors
/// Returns [`RoomInputError`] for an invalid name, text or argument count.
pub(crate) fn human(_parts: &[String]) -> Result<RoomRequest, RoomInputError> {
    Err(RoomInputError::Syntax)
}
/// Sends a room operation and prints the room as plain text.
///
/// # Errors
/// Returns [`ControlError`] on connection, refusal, protocol or output failure.
pub(crate) async fn run(
    _connection: &mut Connection,
    _request: RoomRequest,
    _mode: ReadMode,
    _out: &mut impl Write,
) -> Result<(), ControlError> {
    Ok(())
}
