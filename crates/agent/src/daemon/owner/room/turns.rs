//! Authenticated turn assignments and persisted launch deadlines.
use super::{
    Failure, FailureKind, Owner, OwnerError, Reply, RoomAuthor, RoomEntry, RoomId, RoomKind, Timestamp, refused,
};
use agent_core::{decide::turn::Phase, protocol::RoomTurnAssignment};
use agent_runtime::history::Reader;

impl Owner {
    /// Whether this authenticated author owns a part whose carrying run has started.
    pub(super) fn owns_room_part(&self, author: &RoomAuthor) -> bool {
        matches!(author, RoomAuthor::Supervisor(name) if self.parts.state.room_turn().is_some_and(|turn| turn.current() == name && matches!(turn.phase(), Phase::Running { .. })))
    }

    /// Returns complete retained context only to the queued part's authenticated supervisor.
    pub(super) async fn poll_room_turn(&self, author: &RoomAuthor, include_context: bool) -> Result<Reply, Failure> {
        if !matches!(author, RoomAuthor::Supervisor(_)) {
            return Err(refused("turn assignments are supervisor only"));
        }
        let Some(turn) = self.parts.state.room_turn().filter(|turn| {
            matches!(author, RoomAuthor::Supervisor(name) if turn.current() == name) && turn.phase() == Phase::Queued
        }) else {
            return Ok(Reply::RoomTurn { assignment: None });
        };
        let mut part = RoomTurnAssignment {
            first: turn.first().clone(),
            preceding: Vec::new(),
            turn: Vec::new(),
        };
        if include_context {
            let first = turn.first().clone();
            let through = self
                .parts
                .state
                .room()
                .last()
                .map_or_else(|| turn.latest().clone(), |entry| entry.id.clone());
            let path = self.parts.store.home().history_file();
            let context = tokio::task::spawn_blocking(move || {
                Reader::open(&path)
                    .map_err(agent_runtime::history::RoomContextError::from)?
                    .room_context(&first, &through)
            })
            .await;
            match context {
                Ok(Ok(context)) => {
                    part.preceding = context.preceding().to_vec();
                    part.turn = context.turn().to_vec();
                }
                Ok(Err(_)) | Err(_) => {
                    return Err(Failure {
                        kind: FailureKind::Internal,
                        message: "complete retained room history is unavailable; assignment was not started".into(),
                    });
                }
            }
        }
        Ok(Reply::RoomTurn { assignment: Some(part) })
    }

    /// Acknowledges actual process launch; repeated acknowledgements preserve the first deadline.
    pub(super) async fn start_room_turn(
        &mut self,
        author: &RoomAuthor,
        first: &RoomId,
        started: Timestamp,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        if !matches!(author, RoomAuthor::Supervisor(_)) {
            return Ok(Err(refused("turn assignments are supervisor only")));
        }
        let Some(turn) = self
            .parts
            .state
            .room_turn()
            .filter(|turn| {
                matches!(author, RoomAuthor::Supervisor(name) if turn.current() == name) && turn.first() == first
            })
            .cloned()
        else {
            return Ok(Err(Failure {
                kind: FailureKind::Conflict,
                message: "room assignment has advanced or belongs to another supervisor".into(),
            }));
        };
        if started > Timestamp::now(&self.parts.clock)? {
            return Ok(Err(refused("a room launch cannot start in the future")));
        }
        if turn.phase() == Phase::Queued {
            self.parts.state.set_room_turn(Some(turn.started(started)));
            self.save().await?;
        }
        Ok(Ok(Reply::Applied { tasks: vec![] }))
    }

    /// Records a pass only for the authenticated supervisor owning the current part.
    pub(super) async fn pass_room_turn(
        &mut self,
        author: &RoomAuthor,
        reason: &agent_core::state::RoomText,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let Some(turn) = self.parts.state.room_turn() else {
            return Ok(Err(refused("no turn is open")));
        };
        if !self.owns_room_part(author) {
            return Ok(Err(refused("the current part belongs to another supervisor")));
        }
        self.room_turn_note(format!("{} passed: {}", turn.current(), reason.as_str()))
            .await
    }

    /// Appends a redacted daemon turn entry and advances in the same saved state.
    pub(super) async fn room_turn_note(&mut self, text: String) -> Result<Result<Reply, Failure>, OwnerError> {
        let Ok(text) = text.try_into() else {
            return Ok(Err(refused("turn text exceeds 16 KiB")));
        };
        let Ok(id) = RoomId::next(self.parts.state.room().last().map(|entry| &entry.id)) else {
            return Ok(Err(refused("room identifiers are exhausted")));
        };
        let entry = RoomEntry {
            id,
            at: Timestamp::now(&self.parts.clock)?,
            from: RoomAuthor::Daemon,
            kind: RoomKind::Turn,
            text,
            to: None,
            reply_to: None,
        };
        self.post_room(entry).await
    }

    /// Expires only a launched part; queued time never consumes its answering budget.
    pub(in crate::daemon::owner) async fn expire_room_turn(&mut self, now: Timestamp) -> Result<(), OwnerError> {
        if let Some(turn) = self.parts.state.room_turn()
            && turn.expired(now, self.parts.settings.config.supervision())
        {
            let text = format!("{} did not answer before the turn deadline", turn.current());
            if let Err(failure) = self.room_turn_note(text).await? {
                tracing::warn!(message = %failure.message, "cannot retain room timeout; turn remains open");
            }
        }
        Ok(())
    }
}
