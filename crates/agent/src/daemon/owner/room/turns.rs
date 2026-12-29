//! Authenticated turn assignments and persisted launch deadlines.
use super::{
    Failure, FailureKind, Owner, OwnerError, Reply, RoomAuthor, RoomEntry, RoomId, RoomKind, Timestamp, refused,
};
use agent_core::{
    decide::turn::{Phase, Turn},
    protocol::{ControlToken, RoomTurnAssignment},
};
use agent_runtime::history::Reader;

/// Whether polling requests a summary or one bounded context page.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ContextMode {
    Summary,
    Page,
}
impl From<bool> for ContextMode {
    fn from(include: bool) -> Self {
        if include { Self::Page } else { Self::Summary }
    }
}
impl Owner {
    /// A credential binds fast completion to its issued part, including a post before launch acknowledgement.
    pub(super) fn owns_room_part(&self, author: &RoomAuthor, token: Option<&ControlToken>) -> bool {
        let Some(turn) = self.parts.state.room_turn() else {
            return false;
        };
        if !matches!(author, RoomAuthor::Supervisor(name) if turn.current() == name) {
            return false;
        }
        match &self.room_turn_lease {
            Some(lease) => {
                lease.first == *turn.first()
                    && lease.supervisor == *turn.current()
                    && token.is_some_and(|token| lease.token.authenticates(token))
            }
            None => {
                matches!(turn.phase(), Phase::Running { .. })
                    && match turn.carrier() {
                        Some(expected) => token.is_some_and(|token| expected.authenticates(token)),
                        None => token.is_none(),
                    }
            }
        }
    }

    /// Reads a bounded page pinned to the initial snapshot; missing history skips this part.
    pub(super) async fn poll_room_turn(
        &mut self,
        author: &RoomAuthor,
        mode: ContextMode,
        after: Option<RoomId>,
        through: Option<RoomId>,
        token: Option<&ControlToken>,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        if !matches!(author, RoomAuthor::Supervisor(_)) {
            return Ok(Err(refused("turn assignments are supervisor only")));
        }
        let Some(turn) = self
            .parts
            .state
            .room_turn()
            .filter(|turn| {
                matches!(author, RoomAuthor::Supervisor(name) if turn.current() == name)
                    && turn.phase() == Phase::Queued
            })
            .cloned()
        else {
            return Ok(Ok(Reply::RoomTurn { assignment: None }));
        };
        let mut part = RoomTurnAssignment {
            first: turn.first().clone(),
            preceding: Vec::new(),
            turn: Vec::new(),
            through: None,
            more: false,
            turn_token: None,
        };
        if mode == ContextMode::Page {
            if after.is_some() != through.is_some() {
                return Ok(Err(refused("a continuation needs both room cursors")));
            }
            if after.is_some()
                && (!self.owns_room_part(author, token)
                    || self
                        .room_turn_lease
                        .as_ref()
                        .is_none_or(|lease| through.as_ref() != Some(&lease.through)))
            {
                return Ok(Err(refused("room snapshot credential or boundary changed")));
            }
            let initial = after.is_none();
            let end = through.unwrap_or_else(|| {
                self.parts
                    .state
                    .room()
                    .last()
                    .map_or_else(|| turn.latest().clone(), |entry| entry.id.clone())
            });
            let first = turn.first().clone();
            let path = self.parts.store.home().history_file();
            let bounds = (first.clone(), end.clone());
            let context = tokio::task::spawn_blocking(move || {
                Reader::open(&path)
                    .map_err(agent_runtime::history::RoomContextError::from)?
                    .room_context_page(&first, &end, after.as_ref())
            })
            .await;
            let page = match context {
                Ok(result) => result.map_err(|error| format!("{error:?}")),
                Err(error) => Err(format!("room context task failed: {error:?}")),
            };
            match page {
                Ok(page) => {
                    part.preceding = page.context().preceding().to_vec();
                    part.turn = page.context().turn().to_vec();
                    part.more = page.has_more();
                    part.through = Some(bounds.1.clone());
                }
                Err(error) => {
                    tracing::warn!(first = %bounds.0, through = %bounds.1, error, "cannot read retained room context");
                    self.room_turn_lease = None;
                    if let Err(failure) = self
                        .room_turn_note(format!("{} skipped: retained room context unavailable", turn.current()))
                        .await?
                    {
                        return Ok(Err(failure));
                    }
                    return Ok(Ok(Reply::RoomTurn { assignment: None }));
                }
            }
            if token.is_some() && initial {
                self.room_turn_lease = Some(super::RoomTurnLease {
                    first: turn.first().clone(),
                    supervisor: turn.current().clone(),
                    through: bounds.1,
                    token: crate::control_tokens::generate()?,
                });
            }
            part.turn_token = self.room_turn_lease.as_ref().map(|lease| lease.token.clone());
        }
        Ok(Ok(Reply::RoomTurn { assignment: Some(part) }))
    }

    /// Acknowledges actual process launch; repeated acknowledgements preserve the first deadline.
    pub(super) async fn start_room_turn(
        &mut self,
        author: &RoomAuthor,
        first: &RoomId,
        started: Timestamp,
        token: Option<&ControlToken>,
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
        if (token.is_some() || self.room_turn_lease.is_some() || turn.carrier().is_some())
            && !self.owns_room_part(author, token)
        {
            return Ok(Err(Failure {
                kind: FailureKind::Conflict,
                message: "room carrying-run credential does not match".into(),
            }));
        }
        if started > Timestamp::now(&self.parts.clock)? {
            return Ok(Err(refused("a room launch cannot start in the future")));
        }
        if turn.phase() == Phase::Queued {
            self.parts
                .state
                .set_room_turn(Some(turn.started(started).carried_by(token.cloned())));
            self.save().await?;
        }
        Ok(Ok(Reply::Applied { tasks: vec![] }))
    }

    /// Records a pass only for the authenticated supervisor owning the current part.
    pub(super) async fn pass_room_turn(
        &mut self,
        author: &RoomAuthor,
        reason: &agent_core::state::RoomText,
        token: Option<&ControlToken>,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let Some(turn) = self.parts.state.room_turn() else {
            return Ok(Err(refused("no turn is open")));
        };
        if !self.owns_room_part(author, token) {
            return Ok(Err(refused("the current part belongs to another supervisor")));
        }
        self.room_turn_note(format!("{} passed: {}", turn.current(), reason.as_str()))
            .await
    }

    /// Appends a redacted daemon turn entry and advances in the same saved state.
    pub(super) async fn room_turn_note(&mut self, text: String) -> Result<Result<Reply, Failure>, OwnerError> {
        let next = self.parts.state.room_turn().cloned().and_then(Turn::advance);
        self.record_room_turn_note(text, next).await
    }

    /// Records a note and its selected turn state in the same save.
    async fn record_room_turn_note(
        &mut self,
        text: String,
        next: Option<Turn>,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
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
        self.post_room(entry, None, next).await
    }

    /// Reconciles saved participants without advancing an unaffected current run.
    async fn reconcile_room_turn(&mut self) -> Result<(), OwnerError> {
        let Some(turn) = self.parts.state.room_turn().cloned() else {
            return Ok(());
        };
        let (next, removed) = turn.reconcile_configured(&self.parts.settings.config);
        if removed.is_empty() {
            return Ok(());
        }
        let names = removed.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        if let Err(failure) = self
            .record_room_turn_note(format!("{names} skipped: supervisor no longer configured"), next)
            .await?
        {
            tracing::warn!(message = %failure.message, "cannot retain room reconciliation");
        }
        Ok(())
    }

    /// Expires only a launched part; queued time never consumes its answering budget.
    pub(in crate::daemon::owner) async fn expire_room_turn(&mut self, now: Timestamp) -> Result<(), OwnerError> {
        self.reconcile_room_turn().await?;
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
