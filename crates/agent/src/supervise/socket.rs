//! The supervisor's connection to the daemon's `supervisor.sock`: it sends the supervisor's token with each request
//! and reads the events of a subscription.

use std::path::{Path, PathBuf};

use agent_core::protocol::{
    Client, Command, ControlToken, EncodeError, Event, Frame, MAX_FRAME_BYTES, Outcome, Reply, Request, RequestId,
    SubscribeRequest,
};
use tokio::io::BufReader;
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::lines::{LineError, read_line, write_line};

/// The file of a supervisor's directory that holds its token, as the daemon writes it.
#[cfg_attr(not(test), expect(dead_code, reason = "wired by the loop of step 3.2"))]
const TOKEN_FILE: &str = "token";

/// The longest token file read: a token is 64 bytes, and anything longer is not one.
#[cfg_attr(not(test), expect(dead_code, reason = "wired by the loop of step 3.2"))]
const MAX_TOKEN_BYTES: u64 = 4096;

/// The number of the subscription request: the link sends one request, so it is always the first.
#[cfg_attr(not(test), expect(dead_code, reason = "wired by the loop of step 3.2"))]
const SUBSCRIBE_ID: RequestId = RequestId(1);

/// A connection to `supervisor.sock` that carries the supervisor's token.
#[cfg_attr(not(test), expect(dead_code, reason = "wired by the loop of step 3.2"))]
pub(crate) struct SupervisorLink {
    /// The token sent with every request; never printed.
    token: ControlToken,
    /// What the daemon sends: responses and events, one JSON frame per line.
    reader: BufReader<OwnedReadHalf>,
    /// What is sent to the daemon: requests, one JSON line each.
    writer: OwnedWriteHalf,
}

/// Why the supervisor's connection to the daemon failed.
#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(test), expect(dead_code, reason = "wired by the loop of step 3.2"))]
pub(crate) enum LinkError {
    /// The socket could not be connected to; the daemon is not running or its socket is not there.
    #[error("cannot connect to the supervisor socket {socket:?}")]
    Connect {
        /// The socket that was asked for.
        socket: PathBuf,
        /// The OS failure.
        #[source]
        source: std::io::Error,
    },
    /// The token file could not be read.
    #[error("cannot read the supervisor token {path:?}")]
    Token {
        /// The token file.
        path: PathBuf,
        /// The OS failure.
        #[source]
        source: std::io::Error,
    },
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
    #[error("the daemon refused the subscription: {reason}")]
    Refused {
        /// The reason the daemon gave.
        reason: String,
    },
    /// A line of the daemon is not a protocol frame.
    #[error("the supervisor socket sent a line that is not a protocol frame")]
    Decode(#[source] serde_json::Error),
    /// The daemon closed the connection.
    #[error("the supervisor socket closed the connection")]
    Closed,
}

/// Reads the supervisor's token from `dir/token`, the file the daemon writes for each configured supervisor.
///
/// # Errors
/// [`LinkError::Token`] when the file cannot be read.
#[cfg_attr(not(test), expect(dead_code, reason = "wired by the loop of step 3.2"))]
pub(crate) async fn read_token(dir: &Path) -> Result<ControlToken, LinkError> {
    let path = dir.join(TOKEN_FILE);
    let text = tokio::fs::read_to_string(&path)
        .await
        .map_err(|source| LinkError::Token {
            path: path.clone(),
            source,
        })?;
    if u64::try_from(text.len()).map_or(true, |len| len > MAX_TOKEN_BYTES) {
        return Err(LinkError::Token {
            path,
            source: std::io::Error::other("the token file is longer than a token"),
        });
    }
    Ok(ControlToken::new(text.trim_end().to_owned()))
}

impl SupervisorLink {
    /// Connects to the supervisor socket at `socket`, sending `token` with each request.
    ///
    /// # Errors
    /// [`LinkError::Connect`] when the socket cannot be connected to.
    #[cfg_attr(not(test), expect(dead_code, reason = "wired by the loop of step 3.2"))]
    pub(crate) async fn connect(socket: &Path, token: ControlToken) -> Result<Self, LinkError> {
        let stream = UnixStream::connect(socket).await.map_err(|source| LinkError::Connect {
            socket: socket.to_path_buf(),
            source,
        })?;
        let (read, writer) = stream.into_split();
        Ok(Self {
            token,
            reader: BufReader::new(read),
            writer,
        })
    }

    /// Subscribes to every team's events and waits for the daemon's answer.
    ///
    /// # Errors
    /// [`LinkError::Refused`] when the daemon refuses, or a send or read error.
    #[cfg_attr(not(test), expect(dead_code, reason = "wired by the loop of step 3.2"))]
    pub(crate) async fn subscribe(&mut self) -> Result<(), LinkError> {
        let mut request = Request::new(
            SUBSCRIBE_ID,
            Client::Cli,
            Command::Subscribe(SubscribeRequest { team: None }),
        );
        request.token = Some(self.token.clone());
        let line = request.to_line().map_err(LinkError::Encode)?;
        write_line(&mut self.writer, &line).await.map_err(LinkError::Send)?;
        loop {
            match self.next_frame().await? {
                Frame::Event(_) => {}
                Frame::Response(response) => {
                    return match response.result {
                        Outcome::Ok {
                            reply: Reply::Subscribed { .. },
                        } => Ok(()),
                        Outcome::Ok { .. } => Err(LinkError::Refused {
                            reason: "the daemon answered the subscription with another reply".to_owned(),
                        }),
                        Outcome::Error { error } => Err(LinkError::Refused {
                            reason: format!("{:?}", error.kind),
                        }),
                    };
                }
            }
        }
    }

    /// The next event of the subscription; `None` when the daemon closes the connection.
    ///
    /// # Errors
    /// [`LinkError::Read`] or [`LinkError::Decode`] when a line cannot be read or is not a frame.
    #[cfg_attr(not(test), expect(dead_code, reason = "wired by the loop of step 3.2"))]
    pub(crate) async fn next_event(&mut self) -> Result<Option<Event>, LinkError> {
        loop {
            let line = read_line(&mut self.reader, MAX_FRAME_BYTES)
                .await
                .map_err(LinkError::Read)?;
            let Some(line) = line else {
                return Ok(None);
            };
            match serde_json::from_str::<Frame>(&line).map_err(LinkError::Decode)? {
                Frame::Event(event) => return Ok(Some(event)),
                Frame::Response(_) => {}
            }
        }
    }

    /// The next frame of the daemon, of any kind.
    ///
    /// # Errors
    /// [`LinkError::Closed`] when the daemon closes the connection; the read and decode errors as in
    /// [`Self::next_event`].
    #[cfg_attr(not(test), expect(dead_code, reason = "wired by the loop of step 3.2"))]
    async fn next_frame(&mut self) -> Result<Frame, LinkError> {
        let line = read_line(&mut self.reader, MAX_FRAME_BYTES)
            .await
            .map_err(LinkError::Read)?
            .ok_or(LinkError::Closed)?;
        serde_json::from_str(&line).map_err(LinkError::Decode)
    }
}
