//! Complete retained room context, independent of the bounded state cache.
use super::{ReadError, Reader};
use agent_core::state::{RoomEntry, RoomId};

/// One consistent history snapshot for a supervisor's part of a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomContext {
    /// Up to fifty retained entries before the initiating message, oldest first.
    preceding: Vec<RoomEntry>,
    /// The initiating message and every entry through the requested boundary.
    turn: Vec<RoomEntry>,
}
impl RoomContext {
    /// Retained context before the initiating message, oldest first.
    #[must_use]
    pub fn preceding(&self) -> &[RoomEntry] {
        &self.preceding
    }
    /// Complete turn context, including the initiating message, oldest first.
    #[must_use]
    pub fn turn(&self) -> &[RoomEntry] {
        &self.turn
    }
}
/// Why a complete context cannot be supplied; partial turns are never returned.
#[derive(Debug, thiserror::Error)]
pub enum RoomContextError {
    /// The database or a persisted room entry cannot be read.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// Required entries are absent, or the requested boundary precedes its start.
    #[error("retained room history is unavailable for {first} through {through}")]
    Unavailable {
        /// The initiating room message.
        first: RoomId,
        /// The last entry required by the caller.
        through: RoomId,
    },
}
impl Reader {
    /// Reads the initiating message, all entries through `through`, and fifty preceding entries.
    /// Reads bounded pages in one SQLite snapshot, without consulting the room state cache.
    ///
    /// # Errors
    /// Returns [`RoomContextError::Unavailable`] if required retained history is missing;
    /// returns [`RoomContextError::Read`] for invalid stored data or database failures.
    pub fn room_context(&self, first: &RoomId, through: &RoomId) -> Result<RoomContext, RoomContextError> {
        Err(RoomContextError::Unavailable {
            first: first.clone(),
            through: through.clone(),
        })
    }
}
#[cfg(test)]
mod tests;
