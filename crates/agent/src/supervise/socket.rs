//! The supervisor's connection to `supervisor.sock`: sends the supervisor's token and reads subscription events.

use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::protocol::{
    Client, Command, ControlToken, EncodeError, Event, Frame, MAX_FRAME_BYTES, Outcome, Reply, Request, RequestId,
    StatusRequest, SubscribeRequest,
};
use tokio::io::BufReader;
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::lines::{LineError, read_line_into, write_line};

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

/// Reads the supervisor's token from `dir/token`, the file the daemon writes for each configured supervisor.
///
/// # Errors
/// [`LinkError::Token`] when the file cannot be read or is longer than a token.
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
    /// Connects to the supervisor socket at `socket`, sending `token` with each request.
    ///
    /// # Errors
    /// [`LinkError::Connect`] when the socket cannot be connected to.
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
    ///
    /// # Errors
    /// Any error from [`Self::connect`] or [`Self::subscribe`].
    pub(crate) async fn open(socket: &Path, token: ControlToken) -> Result<Self, LinkError> {
        let mut link = Self::connect(socket, token).await?;
        link.subscribe().await?;
        Ok(link)
    }

    /// Sends one bounded `Status` request to check that the daemon still answers.
    ///
    /// # Errors
    /// [`LinkError`] when the daemon cannot be reached, refuses, or does not answer in time.
    pub(crate) async fn probe(socket: &Path, token: ControlToken) -> Result<(), LinkError> {
        let mut link = Self::connect(socket, token).await?;
        match link.request(Command::Status(StatusRequest { target: None })).await? {
            Outcome::Ok { .. } => Ok(()),
            Outcome::Error { error } => Err(LinkError::Refused(format!("{:?}", error.kind))),
        }
    }

    /// Subscribes to every team's events and waits for the daemon's answer.
    ///
    /// # Errors
    /// [`LinkError::Refused`] when the daemon refuses, [`LinkError::Timeout`] on timeout, or an I/O/decode error.
    pub(crate) async fn subscribe(&mut self) -> Result<(), LinkError> {
        match self
            .request(Command::Subscribe(SubscribeRequest { team: None }))
            .await?
        {
            Outcome::Ok {
                reply: Reply::Subscribed { .. },
            } => Ok(()),
            Outcome::Ok { .. } => Err(LinkError::Refused("unexpected reply to subscribe".to_owned())),
            Outcome::Error { error } => Err(LinkError::Refused(format!("{:?}", error.kind))),
        }
    }

    /// Sends `command` with the supervisor's token and waits up to [`REQUEST_TIMEOUT`] for its response.
    async fn request(&mut self, command: Command) -> Result<Outcome, LinkError> {
        let mut req = Request::new(REQUEST_ID, Client::Cli, command);
        req.token = Some(self.token.clone());
        let line = req.to_line().map_err(LinkError::Encode)?;
        let Ok(result) = tokio::time::timeout(REQUEST_TIMEOUT, async {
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
        result
    }

    /// The next event of the subscription; `None` when the daemon closes the connection.
    ///
    /// Cancel safe: partial lines are kept in the link buffer across `select!` polls.
    ///
    /// # Errors
    /// [`LinkError::Read`] or [`LinkError::Decode`] when a line cannot be read or is not a frame.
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
