//! The daemon's room is independent of every team bus and run queue.
use super::{Client, DecidedBy, Failure, FailureKind, Owner, OwnerError, Reply};
use agent_core::decide::turn::Turn;
use agent_core::protocol::{ControlToken, RoomRequest};

mod actions;
mod turns;
pub(super) mod voting;
use agent_core::state::{RoomAuthor, RoomEntry, RoomId, RoomKind, Timestamp};
use agent_runtime::history::{PersistLogError, RoomAppendError};
use std::num::NonZeroUsize;

use agent_core::ids::RoomRequestId;

/// A page stays below the protocol frame limit even when every text byte needs JSON escaping.
const PAGE: usize = 100;
/// Nanoseconds in a minute, for rounding the rate-limit wait upward.
const MINUTE_NANOS: i128 = 60_000_000_000;
/// Request ids kept per author: an id older than the last 64 posts of its author is unknown, so a
/// repeat after 64 further posts may write a copy once. Matches the 64 of the design decision.
const ROOM_SEEN_KEEP: usize = 64;

/// One post's content before it has an identifier: the author it is attributed to, its text,
/// recipient, the entry it answers and the request id a repeat can be recognised by.
struct RoomPost {
    /// The author the entry carries.
    author: RoomAuthor,
    /// The post's bounded text.
    text: agent_core::state::RoomText,
    /// The named recipient, absent for all supervisors.
    to: Option<agent_core::state::RoomRecipient>,
    /// The entry being answered, absent for a fresh post.
    reply_to: Option<RoomId>,
    /// The post's request id, sent by a client that may repeat its send after a lost answer.
    request: Option<RoomRequestId>,
}

fn refused(message: impl Into<String>) -> Failure {
    Failure {
        kind: FailureKind::Refused,
        message: message.into(),
    }
}

/// Stops carrying credentials: a carried post becomes an authenticated supervisor's post, a carried
/// pass a supervisor's pass, and every other request keeps its shape uncredited.
fn split_credential(request: RoomRequest) -> (RoomRequest, Option<ControlToken>) {
    match request {
        RoomRequest::CarriedPost {
            text,
            reply_to,
            turn,
            request,
        } => (
            RoomRequest::Post {
                text,
                reply_to,
                request,
            },
            Some(turn),
        ),
        RoomRequest::CarriedPass { reason, turn } => (RoomRequest::Pass { reason }, Some(turn)),
        other @ (RoomRequest::HostAction { .. }
        | RoomRequest::PollTurn { .. }
        | RoomRequest::StartTurn { .. }
        | RoomRequest::Read { .. }
        | RoomRequest::Say { .. }
        | RoomRequest::Post { .. }
        | RoomRequest::Pass { .. }) => (other, None),
    }
}

impl Owner {
    /// Shares the daemon's registry with carrying credentials.
    pub(in crate::daemon) fn with_room_secrets(
        mut self,
        secrets: agent_runtime::control_tokens::RuntimeSecrets,
    ) -> Self {
        self.room_secrets = secrets;
        self
    }

    /// Converts the authenticated authority into the room entry's author.
    pub(super) async fn authorized_room_request(
        &mut self,
        client: &Client,
        request: RoomRequest,
        authority: &agent_core::decide::control::Authority,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        if let RoomRequest::HostAction {
            supervisor,
            verb,
            mode: _,
            outcome,
            detail,
        } = &request
        {
            if !matches!(authority, agent_core::decide::control::Authority::Owner)
                || !self.parts.settings.config.supervisors().contains_key(supervisor)
            {
                return Ok(Err(refused(
                    "host actions require the owner and a configured supervisor",
                )));
            }
            let outcome = match outcome {
                agent_core::hostctl::HostOutcome::Done => "done",
                agent_core::hostctl::HostOutcome::Refused => "refused",
                agent_core::hostctl::HostOutcome::Failed => "failed",
            };
            let text = match detail {
                Some(detail) => format!(
                    "supervisor:{supervisor} hostctl {} daemon: {outcome}: {}",
                    verb.name(),
                    agent_core::state::RoomText::as_str(detail)
                ),
                None => format!("supervisor:{supervisor} hostctl {} daemon: {outcome}", verb.name()),
            };
            // Host operations have already ended. Retention neither expires nor advances an open turn.
            return self.record_room_action(&text).await;
        }
        self.room_request(client, request, DecidedBy::from(authority)).await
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
        let now = Timestamp::now(&self.parts.clock)?;
        let since = Timestamp::from_utc(self.started_at)?;
        self.expire_room_turn(now).await?;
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
        let (request, credential) = split_credential(request);
        let (text, to, reply_to, request) = match request {
            RoomRequest::PollTurn {
                include_context,
                after,
                through,
            } => {
                return self
                    .poll_room_turn(&author, turns::ContextMode::from(include_context), after, through)
                    .await;
            }
            RoomRequest::StartTurn { first, started } => {
                return self.start_room_turn(&author, &first, started).await;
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
            RoomRequest::Say {
                supervisor,
                text,
                reply_to,
                request,
            } if matches!(author, RoomAuthor::Human { .. }) => {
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
                (text, supervisor.map(Into::into), reply_to, request)
            }
            RoomRequest::Post {
                text,
                reply_to,
                request,
            } if matches!(author, RoomAuthor::Supervisor(_)) => (text, None, reply_to, request),
            RoomRequest::Pass { reason } if matches!(author, RoomAuthor::Supervisor(_)) => {
                return self.pass_room_turn(&author, &reason, credential.as_ref()).await;
            }
            RoomRequest::HostAction { .. } => return Ok(Err(refused("host actions require proven owner authority"))),
            RoomRequest::Say { .. }
            | RoomRequest::Post { .. }
            | RoomRequest::Pass { .. }
            | RoomRequest::CarriedPost { .. }
            | RoomRequest::CarriedPass { .. } => {
                return Ok(Err(refused("say is human only; post and pass are supervisor only")));
            }
        };
        self.write_room_entry(
            RoomPost {
                author,
                text,
                to,
                reply_to,
                request,
            },
            credential.as_ref(),
            since,
            now,
        )
        .await
    }

    /// Keeps one authenticated post in the room: allocates its identifier, builds its entry, and
    /// hands both to the writer with the turn that follows it.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock, history or state persistence fails.
    async fn write_room_entry(
        &mut self,
        post: RoomPost,
        credential: Option<&ControlToken>,
        since: Timestamp,
        now: Timestamp,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let RoomPost {
            author,
            text,
            to,
            reply_to,
            request,
        } = post;
        if let Some(request) = &request
            && let Some(seen) = self
                .room_seen
                .get(&author)
                .and_then(|entries| entries.iter().rev().find(|(sent, _)| sent == request))
        {
            return Ok(Ok(Reply::Applied {
                tasks: vec![],
                entry: Some(seen.1.clone()),
            }));
        }
        if matches!(author, RoomAuthor::Human { .. })
            && let Some(target) = &reply_to
            && !self.parts.state.room().iter().any(|entry| &entry.id == target)
        {
            return Ok(Err(refused(format!("unknown room entry {target}"))));
        }
        let Ok(id) = RoomId::next(self.parts.state.room().iter().map(|entry| &entry.id).max()) else {
            return Ok(Err(refused("room identifiers are exhausted")));
        };
        let entry = RoomEntry {
            id: id.clone(),
            at: now,
            from: author.clone(),
            kind: RoomKind::Message,
            text,
            to,
            reply_to,
        };
        let next_turn = self.next_room_turn(&entry, credential, since, now);
        let mut reply = self.post_room(entry, next_turn, credential).await?;
        if let Ok(Reply::Applied { entry, .. }) = &mut reply
            && let Some(request) = &request
        {
            let seen = self.room_seen.entry(author).or_default();
            while seen.len() >= ROOM_SEEN_KEEP {
                seen.pop_front();
            }
            seen.push_back((request.clone(), id.clone()));
            // A post sent with a request id answers with the entry its first send wrote, so
            // a client whose answer was lost can wait instead of resending.
            *entry = Some(id);
        }
        Ok(reply)
    }

    /// Selects the saved turn after a human message or authenticated completion.
    fn next_room_turn(
        &self,
        entry: &RoomEntry,
        credential: Option<&ControlToken>,
        since: Timestamp,
        now: Timestamp,
    ) -> Option<Turn> {
        match &entry.from {
            RoomAuthor::Human { .. } => match self.parts.state.room_turn().cloned() {
                Some(mut turn) => {
                    turn.join(entry.id.clone());
                    Some(turn)
                }
                None => Turn::open_at(
                    &self.parts.settings.config,
                    entry.id.clone(),
                    entry.to.as_ref().map(agent_core::state::RoomRecipient::supervisor),
                    since,
                    now,
                ),
            },
            RoomAuthor::Supervisor(_) | RoomAuthor::Daemon
                if self.owns_room_part(&entry.from, credential) || entry.kind == RoomKind::Turn =>
            {
                self.parts.state.room_turn().cloned().and_then(Turn::advance)
            }
            RoomAuthor::Supervisor(_) | RoomAuthor::Daemon => self.parts.state.room_turn().cloned(),
        }
    }

    async fn post_room(
        &mut self,
        entry: RoomEntry,
        next_turn: Option<Turn>,
        credential: Option<&ControlToken>,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let settings = self.parts.settings.config.supervision();
        if let RoomAuthor::Supervisor(name) = &entry.from
            && !self.owns_room_part(&entry.from, credential)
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
            RoomAuthor::Supervisor(name) if !self.owns_room_part(&entry.from, credential) => {
                Some((name.clone(), entry.at))
            }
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
        let retired = self
            .parts
            .state
            .room_turn()
            .and_then(Turn::credential)
            .filter(|old| next_turn.as_ref().and_then(Turn::credential) != Some(*old))
            .cloned();
        self.parts.state.set_room_turn(next_turn);
        self.save().await?;
        if let Some(token) = retired {
            self.room_secrets.retire(&token);
        }
        if let Some((name, at)) = posted {
            self.room_posts.entry(name).or_default().push(at);
        }
        Ok(Ok(Reply::Applied {
            tasks: vec![],
            entry: None,
        }))
    }
}
#[cfg(test)]
mod tests;
#[cfg(test)]
mod turn_tests;

mod deadlines;

#[cfg(test)]
mod proposal_tests;

#[cfg(test)]
pub(in crate::daemon::owner) mod proposal_events_tests;
