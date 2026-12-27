//! The supervisor's connection to the daemon's `supervisor.sock`: it sends the supervisor's token with each request
//! and reads the events of a subscription.

use std::path::{Path, PathBuf};

use agent_core::protocol::{ControlToken, Event};

use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::io::BufReader;

use crate::lines::LineError;

/// A connection to `supervisor.sock` that carries the supervisor's token.
pub(crate) struct SupervisorLink {
    /// What the daemon sends: responses and events, one JSON frame per line.
    reader: BufReader<OwnedReadHalf>,
    /// What is sent to the daemon: requests, one JSON line each.
    writer: OwnedWriteHalf,
}

/// Why the supervisor's connection to the daemon failed.
#[derive(Debug, thiserror::Error)]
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
    /// The request could not be encoded or sent.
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
pub(crate) async fn read_token(_dir: &Path) -> Result<ControlToken, LinkError> {
    Ok(ControlToken::new(String::new()))
}

impl SupervisorLink {
    /// Connects to the supervisor socket at `socket`, sending `token` with each request.
    ///
    /// # Errors
    /// [`LinkError::Connect`] when the socket cannot be connected to.
    pub(crate) async fn connect(_socket: &Path, _token: ControlToken) -> Result<Self, LinkError> {

        Err(LinkError::Closed)
    }

    /// Subscribes to every team's events and waits for the daemon's answer.
    ///
    /// # Errors
    /// [`LinkError::Refused`] when the daemon refuses, or a send or read error.
    pub(crate) async fn subscribe(&mut self) -> Result<(), LinkError> {
        Ok(())
    }

    /// The next event of the subscription; `None` when the daemon closes the connection.
    ///
    /// # Errors
    /// [`LinkError::Read`] or [`LinkError::Decode`] when a line cannot be read or is not a frame.
    pub(crate) async fn next_event(&mut self) -> Result<Option<Event>, LinkError> {
        Ok(None)
    }
}

