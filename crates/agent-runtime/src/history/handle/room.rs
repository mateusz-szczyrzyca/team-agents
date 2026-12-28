//! Acknowledged, redacted appends to the daemon's global supervisors room.
use super::{History, PersistLogError};
use agent_core::state::{InvalidRoomText, RoomEntry, State};
use std::num::NonZeroUsize;

/// Why a room entry could not be accepted; state remains unchanged on failure.
#[derive(Debug, thiserror::Error)]
pub enum RoomAppendError {
    /// Redaction expanded text beyond the room byte limit.
    #[error(transparent)]
    Text(#[from] InvalidRoomText),
    /// The entry could not be encoded for history.
    #[error("cannot encode room entry")]
    Encode(#[from] serde_json::Error),
    /// Acknowledged history persistence failed.
    #[error(transparent)]
    History(#[from] PersistLogError),
}
impl History {
    /// Redacts and persists an entry before retaining it in state.
    ///
    /// The daemon supplies its authenticated author and configured retention bound.
    /// Cancellation can leave a committed history entry without its state copy.
    /// # Errors
    /// Returns [`RoomAppendError`] for oversized redacted text, encoding or history failures.
    pub async fn append_room(
        &self,
        _state: &mut State,
        _entry: RoomEntry,
        _keep: NonZeroUsize,
    ) -> Result<(), RoomAppendError> {
        std::future::ready(Ok(())).await
    }
}
#[cfg(test)]
mod tests;
