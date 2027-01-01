//! Authenticated turn assignments and persisted launch deadlines.
use super::{
    Failure, FailureKind, Owner, OwnerError, Reply, RoomAuthor, RoomEntry, RoomId, RoomKind, Timestamp, refused,
};
use agent_core::{
    decide::turn::{Phase, Turn},
    protocol::{ControlToken, RoomTurnAssignment},
};
use agent_runtime::history::Reader;

/// How far back the room history before a turn reaches (owner 30.12: a supervisor gets the last 24 hours only); older
/// entries stay in the room and on the page, but are not given to the supervisor whose turn it is.
const HISTORY_WINDOW: time::Duration = time::Duration::hours(24);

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
    /// Only the current supervisor's running part accepts completion.
    pub(super) fn owns_room_part(&self, author: &RoomAuthor, credential: Option<&ControlToken>) -> bool {
        self.parts.state.room_turn().is_some_and(|turn| {
            matches!(author, RoomAuthor::Supervisor(name) if turn.current() == name)
                && matches!(turn.phase(), Phase::Running { .. })
                && turn
                    .credential()
                    .is_none_or(|expected| credential.is_some_and(|got| expected.authenticates(got)))
        })
    }

    /// Reads a bounded page pinned to the initial snapshot; missing history skips this part.
    pub(super) async fn poll_room_turn(
        &mut self,
        author: &RoomAuthor,
        mode: ContextMode,
        after: Option<RoomId>,
        through: Option<RoomId>,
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
        };
        if mode == ContextMode::Page {
            if after.is_some() != through.is_some() {
                return Ok(Err(refused("a continuation needs both room cursors")));
            }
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
                    // Owner 30.12: the history before the turn covers the last day only; the turn's own entries stay.
                    let since = Timestamp::now(&self.parts.clock)?.as_utc() - HISTORY_WINDOW;
                    part.preceding = page
                        .context()
                        .preceding()
                        .iter()
                        .filter(|entry| entry.at.as_utc() >= since)
                        .cloned()
                        .collect();
                    part.turn = page.context().turn().to_vec();
                    part.more = page.has_more();
                    part.through = Some(bounds.1.clone());
                }
                Err(error) => {
                    tracing::warn!(first = %bounds.0, through = %bounds.1, error, "cannot read retained room context");
                    if let Err(failure) = self
                        .room_turn_note(format!("{} skipped: retained room context unavailable", turn.current()))
                        .await?
                    {
                        return Ok(Err(failure));
                    }
                    return Ok(Ok(Reply::RoomTurn { assignment: None }));
                }
            }
        }
        Ok(Ok(Reply::RoomTurn { assignment: Some(part) }))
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
            let credential = (self.room_token_factory)()?;
            self.room_secrets.register(&credential);
            self.parts
                .state
                .set_room_turn(Some(turn.started(started).with_credential(credential.clone())));
            self.save().await?;
            return Ok(Ok(Reply::RoomTurnStarted { credential }));
        }
        Ok(Ok(Reply::Applied {
            tasks: vec![],
            entry: None,
        }))
    }

    /// Records a pass only for the authenticated supervisor owning the current part.
    pub(super) async fn pass_room_turn(
        &mut self,
        author: &RoomAuthor,
        reason: &agent_core::state::RoomText,
        credential: Option<&ControlToken>,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let Some(turn) = self.parts.state.room_turn() else {
            return Ok(Err(refused("no turn is open")));
        };
        if !self.owns_room_part(author, credential) {
            return Ok(Err(refused(
                "pass requires the current supervisor and its matching room credential",
            )));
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
        self.post_room(entry, next, None).await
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
