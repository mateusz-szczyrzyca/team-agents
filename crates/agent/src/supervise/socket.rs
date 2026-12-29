//! The supervisor's connection to `supervisor.sock`: sends the supervisor's token and reads subscription events.

use crate::lines::{LineError, read_line_into, write_line};
use agent_core::decide::wait::WaitOwner;
use agent_core::ids::RoundId;
use agent_core::protocol::{
    Client, Command, ControlToken, EncodeError, Event, Frame, MAX_FRAME_BYTES, Outcome, Reply, Request, RequestId,
    ShowRequest, StatusRequest, SubscribeRequest, Target,
};
use agent_core::state::Timestamp;
use agent_core::supervise::RoundOwner;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::BufReader;
use tokio::net::{
    UnixStream,
    unix::{OwnedReadHalf, OwnedWriteHalf},
};

/// The file of a supervisor's directory that holds its token, as the daemon writes it.
const TOKEN_FILE: &str = "token";
/// The longest token file read: a token is 64 bytes, and anything longer is not one.
const MAX_TOKEN_BYTES: u64 = 4096;
/// The number of the single request sent on a supervisor link.
const REQUEST_ID: RequestId = RequestId(1);
/// How long a supervisor request (subscribe or liveness probe) waits for the daemon to answer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// A connection to `supervisor.sock` that carries the supervisor's token.
pub(crate) struct SupervisorLink {
    /// The token sent with every request; never printed.
    token: ControlToken,
    /// What the daemon sends: responses and events, one JSON frame per line.
    reader: BufReader<OwnedReadHalf>,
    /// Bytes of an incomplete line kept across cancel-safe reads.
    line: Vec<u8>,
    /// What is sent to the daemon: requests, one JSON line each.
    writer: OwnedWriteHalf,
}
/// Why the supervisor's connection to the daemon failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LinkError {
    /// The socket could not be connected to; the daemon is not running or its socket is not there.
    #[error("cannot connect to the supervisor socket {0:?}")]
    Connect(PathBuf, #[source] std::io::Error),
    /// The token file could not be read.
    #[error("cannot read the supervisor token {0:?}")]
    Token(PathBuf, #[source] std::io::Error),
    /// The request could not be encoded.
    #[error("cannot encode a request for the supervisor socket")]
    Encode(#[source] EncodeError),
    /// The request could not be sent.
    #[error("cannot send a request to the supervisor socket")]
    Send(#[source] LineError),
    /// The daemon's answer could not be read.
    #[error("cannot read from the supervisor socket")]
    Read(#[source] LineError),
    /// The daemon refused the subscription: the reason is its own.
    #[error("the daemon refused the subscription: {0}")]
    Refused(String),
    /// A line of the daemon is not a protocol frame.
    #[error("the supervisor socket sent a line that is not a protocol frame")]
    Decode(#[source] serde_json::Error),
    /// The daemon closed the connection.
    #[error("the supervisor socket closed the connection")]
    Closed,
    /// The daemon did not answer a request within the allowed time.
    #[error("the supervisor socket did not answer in time")]
    Timeout,
}
/// Parses an idle round's `waiting` line into its owner and UTC start time, or `None` when unowned or undated.
#[must_use]
pub(crate) fn parse_wait_line(line: &str) -> Option<(RoundOwner, Timestamp)> {
    let (_, after_owed) = line.split_once(", owed by ")?;
    let (owner_text, raw) = after_owed.split_once(" since ")?;
    let ts: Timestamp = raw.split([',', ' ']).next()?.parse().ok()?;
    let owner = if owner_text == WaitOwner::Harness.text() {
        RoundOwner::Harness
    } else {
        RoundOwner::Agent
    };
    Some((owner, ts))
}
/// Reads the supervisor's token from `dir/token`, failing with [`LinkError::Token`] if unreadable or too long.
pub(crate) async fn read_token(dir: &Path) -> Result<ControlToken, LinkError> {
    let path = dir.join(TOKEN_FILE);
    let text = tokio::fs::read_to_string(&path)
        .await
        .map_err(|s| LinkError::Token(path.clone(), s))?;
    if !u64::try_from(text.len()).is_ok_and(|len| len <= MAX_TOKEN_BYTES) {
        return Err(LinkError::Token(path, std::io::Error::other("token file too long")));
    }
    Ok(ControlToken::new(text.trim_end().to_owned()))
}
impl SupervisorLink {
    /// Connects to `socket`, sending `token` with each request.
    pub(crate) async fn connect(socket: &Path, token: ControlToken) -> Result<Self, LinkError> {
        let (read, writer) = UnixStream::connect(socket)
            .await
            .map_err(|s| LinkError::Connect(socket.to_path_buf(), s))?
            .into_split();
        Ok(Self {
            token,
            reader: BufReader::new(read),
            line: Vec::new(),
            writer,
        })
    }
    /// Connects to `socket` and subscribes to every team's events.
    pub(crate) async fn open(socket: &Path, token: ControlToken) -> Result<Self, LinkError> {
        let mut link = Self::connect(socket, token).await?;
        link.subscribe().await?;
        Ok(link)
    }
    /// Sends one bounded `Status` request to check that the daemon still answers.
    pub(crate) async fn probe(socket: &Path, token: ControlToken) -> Result<(), LinkError> {
        let mut link = Self::connect(socket, token).await?;
        let _reply = link.request(Command::Status(StatusRequest { target: None })).await?;
        Ok(())
    }
    /// Queries open rounds via `Status` and `Show`, returning `(round_id, waiting_line)` for each idle round.
    pub(crate) async fn open_round_waits(
        socket: &Path,
        token: ControlToken,
    ) -> Result<Vec<(RoundId, String)>, LinkError> {
        let mut link = Self::connect(socket, token).await?;
        let (Reply::Teams { teams } | Reply::Overview { teams, .. }) =
            link.request(Command::Status(StatusRequest { target: None })).await?
        else {
            return Err(LinkError::Refused("unexpected reply to status".to_owned()));
        };
        let mut waits = Vec::new();
        for round in teams
            .into_iter()
            .flat_map(|t| t.rounds)
            .filter(agent_core::state::Round::is_open)
        {
            let req = Command::Show(ShowRequest {
                target: Target::Round(round.id().clone()),
            });
            let Reply::Round { round: detail } = link.request(req).await? else {
                return Err(LinkError::Refused("unexpected reply to show".to_owned()));
            };
            if let Some(waiting) = detail.waiting {
                waits.push((round.id().clone(), waiting));
            }
        }
        Ok(waits)
    }
    /// Subscribes to every team's events and waits for the daemon's answer.
    pub(crate) async fn subscribe(&mut self) -> Result<(), LinkError> {
        let reply = self
            .request(Command::Subscribe(SubscribeRequest { team: None }))
            .await?;
        matches!(reply, Reply::Subscribed { .. })
            .then_some(())
            .ok_or_else(|| LinkError::Refused("unexpected reply to subscribe".to_owned()))
    }
    /// Sends `command` with the supervisor's token and waits up to [`REQUEST_TIMEOUT`] for its reply.
    async fn request(&mut self, command: Command) -> Result<Reply, LinkError> {
        match self.request_outcome(command).await? {
            Outcome::Ok { reply } => Ok(reply),
            Outcome::Error { error } => Err(LinkError::Refused(format!("{:?}", error.kind))),
        }
    }
    /// Retains typed refusals for assignment acknowledgements that may have become stale.
    async fn request_outcome(&mut self, command: Command) -> Result<Outcome, LinkError> {
        self.request_with_turn_token(command, None).await
    }
    /// Sends a carrying-run credential without exposing it in client identities.
    async fn request_with_turn_token(
        &mut self,
        command: Command,
        turn_token: Option<ControlToken>,
    ) -> Result<Outcome, LinkError> {
        let mut req = Request::new(REQUEST_ID, Client::Cli, command);
        req.turn_token = turn_token;
        req.token = Some(self.token.clone());
        let line = req.to_line().map_err(LinkError::Encode)?;
        let Ok(outcome) = tokio::time::timeout(REQUEST_TIMEOUT, async {
            write_line(&mut self.writer, &line).await.map_err(LinkError::Send)?;
            loop {
                if let Frame::Response(response) = self.next_frame().await?.ok_or(LinkError::Closed)? {
                    return Ok(response.result);
                }
            }
        })
        .await
        else {
            return Err(LinkError::Timeout);
        };
        outcome
    }
    /// The next event of the subscription (cancel-safe); `None` when the daemon closes the connection.
    pub(crate) async fn next_event(&mut self) -> Result<Option<Event>, LinkError> {
        while let Some(frame) = self.next_frame().await? {
            if let Frame::Event(event) = frame {
                return Ok(Some(event));
            }
        }
        Ok(None)
    }
    /// Reads the next protocol frame, or `None` when the daemon closes the connection.
    async fn next_frame(&mut self) -> Result<Option<Frame>, LinkError> {
        let Some(line) = read_line_into(&mut self.reader, &mut self.line, MAX_FRAME_BYTES)
            .await
            .map_err(LinkError::Read)?
        else {
            return Ok(None);
        };
        serde_json::from_str(&line).map(Some).map_err(LinkError::Decode)
    }
}

/// Credentials and socket used only for the authenticated room assignment lifecycle.
#[derive(Clone)]
pub(crate) struct RoomTurnSession {
    /// The daemon's supervisor socket.
    pub(crate) socket: PathBuf,
    /// The supervisor's own token; never printed.
    pub(crate) token: ControlToken,
}
/// A named polling mode separates queue discovery from retained-context transport.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoomPollMode {
    Summary,
    Context,
}
impl RoomTurnSession {
    /// Collects bounded pages of one pinned snapshot, discarding partial context on failure.
    pub(crate) async fn assignment(
        &self,
        mode: RoomPollMode,
    ) -> Result<Option<agent_core::protocol::RoomTurnAssignment>, LinkError> {
        let mut combined: Option<agent_core::protocol::RoomTurnAssignment> = None;
        let mut after = None;
        let mut through = None;
        // Opt in to carrying-run authentication; older clients remain on their legacy launch lifecycle.
        let mut turn_token = if mode == RoomPollMode::Context {
            Some(crate::control_tokens::generate().map_err(|error| LinkError::Refused(error.to_string()))?)
        } else {
            None
        };
        loop {
            let mut link = SupervisorLink::connect(&self.socket, self.token.clone()).await?;
            let outcome = link
                .request_with_turn_token(
                    Command::Room(agent_core::protocol::RoomRequest::PollTurn {
                        include_context: mode == RoomPollMode::Context,
                        after: after.clone(),
                        through: through.clone(),
                    }),
                    turn_token.clone(),
                )
                .await?;
            let page = match outcome {
                Outcome::Ok {
                    reply: Reply::RoomTurn { assignment: Some(page) },
                } => page,
                Outcome::Ok {
                    reply: Reply::RoomTurn { assignment: None },
                } => return Ok(None),
                Outcome::Error { error } => return Err(LinkError::Refused(format!("{:?}", error.kind))),
                Outcome::Ok { .. } => return Err(LinkError::Refused("unexpected reply to room poll".into())),
            };
            if let Some(full) = &mut combined {
                if page.first != full.first
                    || page.through != full.through
                    || page.turn_token != full.turn_token
                    || !page.preceding.is_empty()
                    || page
                        .turn
                        .first()
                        .is_none_or(|entry| after.as_ref().is_none_or(|id| entry.id <= *id))
                {
                    return Err(LinkError::Refused("inconsistent room context page".into()));
                }
                full.turn.extend(page.turn.clone());
                full.more = page.more;
            } else {
                combined = Some(page.clone());
            }
            if !page.more {
                return Ok(combined);
            }
            after = page.turn.last().map(|entry| entry.id.clone());
            through = page.through;
            turn_token = page.turn_token;
            if after.is_none() || through.is_none() {
                return Err(LinkError::Refused("room context page made no progress".into()));
            }
        }
    }
    /// Acknowledges an actual launch; false means the assignment already advanced.
    pub(crate) async fn started(
        &self,
        first: agent_core::state::RoomId,
        started: Timestamp,
    ) -> Result<bool, LinkError> {
        self.started_with_token(first, started, None).await
    }
    /// Acknowledges launch using the completion credential issued with the snapshot.
    pub(crate) async fn started_with_token(
        &self,
        first: agent_core::state::RoomId,
        started: Timestamp,
        token: Option<ControlToken>,
    ) -> Result<bool, LinkError> {
        let mut link = SupervisorLink::connect(&self.socket, self.token.clone()).await?;
        match link
            .request_with_turn_token(
                Command::Room(agent_core::protocol::RoomRequest::StartTurn { first, started }),
                token,
            )
            .await?
        {
            Outcome::Ok {
                reply: Reply::Applied { .. },
            } => Ok(true),
            Outcome::Error { error } if error.kind == agent_core::protocol::FailureKind::Conflict => Ok(false),
            Outcome::Error { error } => Err(LinkError::Refused(format!("{:?}", error.kind))),
            Outcome::Ok { .. } => Err(LinkError::Refused("unexpected reply to room start".to_owned())),
        }
    }
}
#[cfg(test)]
mod turn_tests;
