//! Action retention shares the room's redactor and persistence without advancing a turn.
use super::{Failure, Owner, OwnerError, Reply, RoomAuthor, RoomEntry, RoomId, RoomKind, Timestamp, refused};

impl Owner {
    /// Retains a trusted final socket outcome before acknowledging it to the connection.
    pub(in crate::daemon) async fn record_room_action(
        &mut self,
        text: &str,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        if self.parts.settings.config.supervisors().is_empty() {
            return Ok(Ok(Reply::Applied { tasks: vec![] }));
        }
        let Ok(id) = RoomId::next(self.parts.state.room().iter().map(|entry| &entry.id).max()) else {
            return Ok(Err(refused("room identifiers are exhausted")));
        };
        let text = self
            .history
            .bounded_room_text(text)
            .map_err(agent_runtime::history::RoomAppendError::from)?;
        let entry = RoomEntry {
            id,
            at: Timestamp::now(&self.parts.clock)?,
            from: RoomAuthor::Daemon,
            kind: RoomKind::Action,
            text,
            to: None,
            reply_to: None,
        };
        self.post_room(entry, self.parts.state.room_turn().cloned()).await
    }
}
