//! The daemon's room is independent of every team bus and run queue.
use super::{Client, DecidedBy, Failure, FailureKind, Owner, OwnerError, Reply};
use agent_core::decide::turn::Turn;
use agent_core::protocol::{ControlToken, RoomRequest};

/// Completion authority issued only to the carrying run of the current part.
pub(super) struct RoomTurnLease {
    /// Opening message and supervisor prevent reuse after advancement.
    first: RoomId,
    /// Supervisor receiving the assignment.
    supervisor: agent_core::ids::SupervisorName,
    /// Last entry pinned for context continuation.
    through: RoomId,
    /// Unprinted completion credential, copied into the turn at launch acknowledgement.
    token: ControlToken,
}
mod turns;
use agent_core::state::{RoomAuthor, RoomEntry, RoomId, RoomKind, Timestamp};
use agent_runtime::history::{PersistLogError, RoomAppendError};
use std::num::NonZeroUsize;

/// A page stays below the protocol frame limit even when every text byte needs JSON escaping.
const PAGE: usize = 100;
/// Nanoseconds in a minute, for rounding the rate-limit wait upward.
const MINUTE_NANOS: i128 = 60_000_000_000;

fn refused(message: impl Into<String>) -> Failure {
    Failure {
        kind: FailureKind::Refused,
        message: message.into(),
    }
}

impl Owner {
    /// Keeps carrying-run credentials separate from the recorded author.
    pub(super) async fn authorized_room_request(
        &mut self,
        client: &Client,
        request: RoomRequest,
        authority: &agent_core::decide::control::Authority,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let by = DecidedBy::from(authority);
        match authority {
            agent_core::decide::control::Authority::SupervisorTurn { turn_token, .. } => {
                self.room_request_with_token(client, request, by, Some(turn_token))
                    .await
            }
            _ => self.room_request(client, request, by).await,
        }
    }

    /// Reads the room or retains a message under its authenticated author.
    ///
    /// # Errors
    /// Returns [`OwnerError`] if the clock, history or state persistence fails.
    pub(super) async fn room_request(
        &mut self,
        client: &Client,
        request: RoomRequest,
        by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        self.room_request_with_token(client, request, by, None).await
    }

    /// Dispatches a room operation with its optional carrying-run credential.
    pub(super) async fn room_request_with_token(
        &mut self,
        client: &Client,
        request: RoomRequest,
        by: DecidedBy,
        token: Option<&ControlToken>,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        self.expire_room_turn(Timestamp::now(&self.parts.clock)?).await?;
        if self.parts.settings.config.supervisors().is_empty() {
            return Ok(Err(refused("no supervisor is configured")));
        }
        let author = match by {
            DecidedBy::Human => RoomAuthor::Human {
                login: match client {
                    Client::Dashboard { login } => Some(login.clone()),
                    Client::Cli | Client::Run { .. } => None,
                },
            },
            DecidedBy::Supervisor { name } => RoomAuthor::Supervisor(name),
            DecidedBy::Run { .. } => return Ok(Err(refused("team runs cannot reach the room"))),
        };
        let (text, to, reply_to) = match request {
            RoomRequest::PollTurn {
                include_context,
                after,
                through,
            } => {
                return self
                    .poll_room_turn(
                        &author,
                        turns::ContextMode::from(include_context),
                        after,
                        through,
                        token,
                    )
                    .await;
            }
            RoomRequest::StartTurn { first, started } => {
                return self.start_room_turn(&author, &first, started, token).await;
            }
            RoomRequest::Read { since } => {
                let mut entries = self
                    .parts
                    .state
                    .room()
                    .iter()
                    .filter(|entry| since.as_ref().is_none_or(|id| entry.id > *id));
                let page = entries.by_ref().take(PAGE).cloned().collect();
                return Ok(Ok(Reply::Room {
                    entries: page,
                    more: entries.next().is_some(),
                }));
            }
            RoomRequest::Say { supervisor, text } if matches!(author, RoomAuthor::Human { .. }) => {
                if let Some(name) = &supervisor {
                    let configured = self.parts.settings.config.supervisors();
                    if !configured.contains_key(name) {
                        return Ok(Err(refused(format!(
                            "unknown supervisor {name}; configured supervisors: {}",
                            configured
                                .keys()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ))));
                    }
                }
                (text, supervisor.map(Into::into), None)
            }
            RoomRequest::Post { text, reply_to } if matches!(author, RoomAuthor::Supervisor(_)) => {
                (text, None, reply_to)
            }
            RoomRequest::Pass { reason } if matches!(author, RoomAuthor::Supervisor(_)) => {
                return self.pass_room_turn(&author, &reason, token).await;
            }
            RoomRequest::Say { .. } | RoomRequest::Post { .. } | RoomRequest::Pass { .. } => {
                return Ok(Err(refused("say is human only; post and pass are supervisor only")));
            }
        };
        let Ok(id) = RoomId::next(self.parts.state.room().iter().map(|entry| &entry.id).max()) else {
            return Ok(Err(refused("room identifiers are exhausted")));
        };
        let entry = RoomEntry {
            id,
            at: Timestamp::now(&self.parts.clock)?,
            from: author,
            kind: RoomKind::Message,
            text,
            to,
            reply_to,
        };
        let next_turn = self.next_room_turn(&entry, token);
        self.post_room(entry, token, next_turn).await
    }

    /// Selects the saved turn after a human message or authenticated completion.
    fn next_room_turn(&self, entry: &RoomEntry, token: Option<&ControlToken>) -> Option<Turn> {
        match &entry.from {
            RoomAuthor::Human { .. } => match self.parts.state.room_turn().cloned() {
                Some(mut turn) => {
                    turn.join(entry.id.clone());
                    Some(turn)
                }
                None => Turn::open(
                    &self.parts.settings.config,
                    entry.id.clone(),
                    entry.to.as_ref().map(agent_core::state::RoomRecipient::supervisor),
                ),
            },
            RoomAuthor::Supervisor(_) | RoomAuthor::Daemon
                if self.owns_room_part(&entry.from, token) || entry.kind == RoomKind::Turn =>
            {
                self.parts.state.room_turn().cloned().and_then(Turn::advance)
            }
            RoomAuthor::Supervisor(_) | RoomAuthor::Daemon => self.parts.state.room_turn().cloned(),
        }
    }

    async fn post_room(
        &mut self,
        entry: RoomEntry,
        token: Option<&ControlToken>,
        next_turn: Option<Turn>,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let settings = self.parts.settings.config.supervision();
        if let RoomAuthor::Supervisor(name) = &entry.from
            && !self.owns_room_part(&entry.from, token)
        {
            let posts = self.room_posts.entry(name.clone()).or_default();
            posts.retain(|at| entry.at.as_utc() - at.as_utc() < time::Duration::hours(1));
            if posts.len() >= usize::from(settings.posts_per_hour())
                && let Some(oldest) = posts.first()
            {
                let remaining = time::Duration::hours(1) - (entry.at.as_utc() - oldest.as_utc());
                let minutes = remaining.whole_nanoseconds().saturating_add(MINUTE_NANOS - 1) / MINUTE_NANOS;
                return Ok(Err(refused(format!(
                    "room posting limit reached; wait {minutes} minutes"
                ))));
            }
        }
        let Some(keep) = NonZeroUsize::new(usize::from(settings.room_keep())) else {
            return Ok(Err(refused("invalid room retention limit")));
        };
        let posted = match &entry.from {
            RoomAuthor::Supervisor(name) if !self.owns_room_part(&entry.from, token) => Some((name.clone(), entry.at)),
            RoomAuthor::Human { .. } | RoomAuthor::Daemon | RoomAuthor::Supervisor(_) => None,
        };
        match self.history.append_room(&mut self.parts.state, entry, keep).await {
            Ok(()) => {}
            Err(RoomAppendError::Text(_) | RoomAppendError::History(PersistLogError::SecretIdentity)) => {
                let message = "redacted room text exceeds 16 KiB or identity contains a credential";
                return Ok(Err(refused(message)));
            }
            Err(error) => return Err(error.into()),
        }
        if self.parts.state.room_turn().map(|turn| (turn.first(), turn.current()))
            != next_turn.as_ref().map(|turn| (turn.first(), turn.current()))
        {
            self.room_turn_lease = None;
        }
        self.parts.state.set_room_turn(next_turn);
        self.save().await?;
        if let Some((name, at)) = posted {
            self.room_posts.entry(name).or_default().push(at);
        }
        Ok(Ok(Reply::Applied { tasks: vec![] }))
    }
}
#[cfg(test)]
mod tests;
#[cfg(test)]
mod turn_tests;
