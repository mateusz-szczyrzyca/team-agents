//! Action retention shares the room's redactor and persistence without advancing a turn.
use super::{Failure, Owner, OwnerError, Reply, RoomAuthor, RoomEntry, RoomId, RoomKind, Timestamp, refused};

impl Owner {
    /// Rejects known identity collisions before a supervisor command can change anything.
    pub(in crate::daemon) fn check_room_action(&self) -> Result<Option<RoomId>, Failure> {
        if self.parts.settings.config.supervisors().is_empty() {
            return Ok(None);
        }
        let id = RoomId::next(self.parts.state.room().iter().map(|entry| &entry.id).max())
            .map_err(|_exhausted| refused("room identifiers are exhausted"))?;
        self.history
            .check_room_identities(&[&id.to_string(), "daemon"])
            .map_err(|error| refused(format!("cannot record room action: {error}")))?;
        Ok(Some(id))
    }

    /// Replies to the socket preflight without changing room state.
    pub(in crate::daemon) fn check_action_request(&self, reply: tokio::sync::oneshot::Sender<Result<(), Failure>>) {
        if reply.send(self.check_room_action().map(|_id| ())).is_err() {
            tracing::debug!(
                event = agent_core::log::LogEvent::PeerGone.as_str(),
                "the action preflight connection closed"
            );
        }
    }

    /// Reports audit persistence failures to the connection without stopping the owner.
    pub(in crate::daemon) async fn record_action_request(
        &mut self,
        text: &str,
        reply: tokio::sync::oneshot::Sender<Result<Reply, Failure>>,
    ) {
        // The command may already have taken effect, so its audit error is a separate outcome.
        let result = match self.record_room_action(text).await {
            Ok(result) => result,
            Err(error) => Err(Failure {
                kind: agent_core::protocol::FailureKind::Internal,
                message: agent_runtime::process::error_chain(&error),
            }),
        };
        if reply.send(result).is_err() {
            tracing::debug!(
                event = agent_core::log::LogEvent::PeerGone.as_str(),
                "the action retention connection closed"
            );
        }
    }

    /// Retains a trusted final socket outcome before acknowledging it to the connection.
    pub(in crate::daemon) async fn record_room_action(
        &mut self,
        text: &str,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let id = match self.check_room_action() {
            Ok(Some(id)) => id,
            Ok(None) => return Ok(Ok(Reply::Applied { tasks: vec![] })),
            Err(failure) => return Ok(Err(failure)),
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
        self.post_room(entry, self.parts.state.room_turn().cloned(), None).await
    }
}
