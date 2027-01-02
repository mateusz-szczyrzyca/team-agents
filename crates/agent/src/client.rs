//! The client of the daemon's socket: what every command but `agent daemon` talks through.
//!
//! One [`Connection`] sends requests, one at a time, and reads their answers: the control protocol of
//! `docs/state.md`, one JSON line each way. Every wait is bounded, except the wait for a command whose answer comes when
//! work is over, including `agent remove` ([`Connection::request_until_answered`]): those wait for the daemon's outcome.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::protocol::{
    Client, Command, EncodeError, Failure, Frame, MAX_FRAME_BYTES, Outcome, ProtocolError, Reply, ReplyFormat, Request,
    RequestId, ResourceStatus, Response, Versions,
};
use agent_core::state::Timestamp;
use tokio::io::BufReader;
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time::timeout;

mod credentials;

use crate::environment::RunEnvironment;
use crate::lines::{LineError, read_line, write_line};

/// The number of a connection's first request.
const FIRST_REQUEST: u64 = 1;

/// How long a connection may take to be made.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the daemon may take to answer a request.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a request to the daemon failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ClientError {
    /// The request identity could not be selected.
    #[error(transparent)]
    Credentials(#[from] credentials::CredentialError),
    /// Nothing listens on the socket: the daemon is not running.
    #[error("the daemon is not running (nothing listens on {socket:?}): start it with `agent daemon`")]
    NotRunning {
        /// The socket.
        socket: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The socket cannot be connected to.
    #[error("cannot connect to the daemon at {socket:?}")]
    Connect {
        /// The socket.
        socket: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The connection took too long to be made.
    #[error("the daemon at {socket:?} did not accept the connection within {waited:?}")]
    ConnectTimeout {
        /// The socket.
        socket: PathBuf,
        /// How long it was waited for.
        waited: Duration,
    },
    /// The request cannot be written as JSON.
    #[error("cannot encode the request")]
    Encode(#[from] EncodeError),
    /// The stream failed or carried a line that is not text.
    #[error("the conversation with the daemon failed")]
    Line(#[from] LineError),
    /// The daemon sent a line that is not a valid message of this protocol.
    #[error("the daemon sent a message this client cannot read")]
    Protocol(#[from] ProtocolError),
    /// The daemon closed the connection before it answered.
    #[error("the daemon closed the connection without answering")]
    Closed,
    /// The daemon did not answer in time.
    #[error("the daemon did not answer within {waited:?}")]
    Timeout {
        /// How long it was waited for.
        waited: Duration,
    },
    /// The daemon answered another request than the one asked.
    #[error("the daemon answered request {}, not request {}", .found.0, .expected.0)]
    WrongAnswer {
        /// The request that was asked.
        expected: RequestId,
        /// The one the answer is for.
        found: RequestId,
    },
    /// The daemon refused the request.
    #[error("the daemon refused the request: {}", .0.message)]
    Refused(Failure),
}

/// Whether `error` is how a daemon that does not know a request's protocol format refuses it.
fn refused_format(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Closed
            | ClientError::WrongAnswer {
                found: RequestId(0),
                ..
            }
            | ClientError::Refused(Failure {
                kind: agent_core::protocol::FailureKind::Invalid,
                ..
            })
    )
}

/// A connection to the daemon.
#[derive(Debug)]
pub(crate) struct Connection {
    /// Inherited run variables, retained across reconnects.
    run: RunEnvironment,
    /// What the daemon sends.
    reader: BufReader<OwnedReadHalf>,
    /// What is sent to it.
    writer: OwnedWriteHalf,
    /// The ID of the next request.
    next_id: u64,
    /// Split interpretation attached to the latest response.
    split: Option<String>,
    /// The versions of the daemon the latest response carried, when it was an answer to a status request that told them.
    daemon_versions: Option<Versions>,
    /// The state of each shared device the latest response carried; empty when it carried none.
    resources: Vec<ResourceStatus>,
    /// The end of the restart drain the latest response carried, when it carried one.
    drain_until: Option<Timestamp>,
    /// Socket used for a single reconnect after a rejected read-only negotiation.
    socket: PathBuf,
    /// Negotiation result, cached for subsequent split-aware requests.
    format: Option<ReplyFormat>,
    /// Resume capability, negotiated separately from cached status formats.
    resume_format: Option<ReplyFormat>,
}

impl Connection {
    /// The split interpretation of the latest response, when it answered a split proposal.
    pub(crate) fn split_acknowledgement(&self) -> Option<&str> {
        self.split.as_deref()
    }

    /// The versions of the daemon that answered the latest request, when that answer told them.
    pub(crate) fn daemon_versions(&self) -> Option<&Versions> {
        self.daemon_versions.as_ref()
    }

    /// The end of the restart drain the latest answer carried, when it carried one.
    pub(crate) fn drain_until(&self) -> Option<Timestamp> {
        self.drain_until
    }

    /// Connects to the daemon at `socket`.
    ///
    /// # Errors
    /// [`ClientError::NotRunning`] when nothing listens there, [`ClientError::Connect`] and
    /// [`ClientError::ConnectTimeout`].
    pub(crate) async fn connect(socket: &Path) -> Result<Self, ClientError> {
        Self::connect_with_run(socket, RunEnvironment::from_process()).await
    }

    /// Connects using a captured environment, including when protocol negotiation reconnects.
    async fn connect_with_run(socket: &Path, run: RunEnvironment) -> Result<Self, ClientError> {
        use std::borrow::Cow;
        let socket = match &run.supervisor {
            Some(supervisor) => Cow::Owned(credentials::supervisor_socket_path(supervisor)),
            None => Cow::Borrowed(socket),
        };
        let stream = match timeout(CONNECT_TIMEOUT, UnixStream::connect(&socket)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(source))
                if matches!(
                    source.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Err(ClientError::NotRunning {
                    socket: socket.into_owned(),
                    source,
                });
            }
            Ok(Err(source)) => {
                return Err(ClientError::Connect {
                    socket: socket.into_owned(),
                    source,
                });
            }
            // The elapsed time carries nothing but the fact; the error names how long it was waited.
            Err(_elapsed) => {
                return Err(ClientError::ConnectTimeout {
                    socket: socket.into_owned(),
                    waited: CONNECT_TIMEOUT,
                });
            }
        };
        let (read, writer) = stream.into_split();
        Ok(Self {
            run,
            reader: BufReader::new(read),
            writer,
            next_id: FIRST_REQUEST,
            split: None,
            daemon_versions: None,
            resources: Vec::new(),
            drain_until: None,
            socket: socket.into_owned(),
            format: None,
            resume_format: None,
        })
    }

    /// Sends `command` as `client` and returns the daemon's reply.
    ///
    /// # Errors
    /// [`ClientError`]: the conversation failed, or the daemon answered with an error.
    pub(crate) async fn request(&mut self, client: Client, command: Command) -> Result<Reply, ClientError> {
        if matches!(command, Command::Status(_) | Command::Show(_)) {
            self.request_plan(client, command).await
        } else if matches!(command, Command::Resume(_)) {
            self.request_resume(client, command).await
        } else if matches!(command, Command::Answer(_)) {
            self.request_split(client, command).await
        } else if matches!(command, Command::Swap(_) | Command::Add(_)) {
            self.request_swap(client, command).await
        } else {
            self.converse(client, command, Some(REQUEST_TIMEOUT)).await
        }
    }

    /// Negotiates a richer resume reply using only status probes, then sends the mutation once.
    async fn request_resume(&mut self, client: Client, command: Command) -> Result<Reply, ClientError> {
        let format = if let Some(format) = self.resume_format {
            format
        } else {
            // A cached status format does not establish whether the daemon supports resume details.
            self.format = None;
            let (format, _) = self.negotiate_formats(&client, &[ReplyFormat::Resume]).await?;
            self.resume_format = Some(format);
            format
        };
        self.converse_format(client, command, Some(REQUEST_TIMEOUT), format)
            .await
    }

    /// Sends `command` like [`Connection::request`] and waits for the answer for as long as the daemon takes.
    ///
    /// For a command whose answer comes when work is over: a gate waits for the gates asked before it, and then runs;
    /// a start fetches the base from `origin` first; a removal waits until its files are deleted. The daemon controls
    /// those operations, and a daemon that ends closes the connection, which [`ClientError::Closed`] reports.
    ///
    /// # Errors
    /// [`ClientError`]: the conversation failed, or the daemon answered with an error.
    pub(crate) async fn request_until_answered(
        &mut self,
        client: Client,
        command: Command,
    ) -> Result<Reply, ClientError> {
        self.converse(client, command, None).await
    }

    /// Requests status replies carrying idle causes (protocol 13), falling back to earlier supported formats.
    pub(crate) async fn request_status(&mut self, client: Client, command: Command) -> Result<Reply, ClientError> {
        let (mut format, mut probe_reply) = self.negotiate_through_shares(&client).await?;
        if format == ReplyFormat::Shares
            && probe_reply.is_some()
            && let Some(reply) = self.upgrade_to_idle_cause(&client).await?
        {
            format = ReplyFormat::IdleCause;
            probe_reply = Some(reply);
        }
        self.finish_status_request(client, command, format, probe_reply).await
    }

    /// Asks for the state of the shared devices and the end of a restart drain with a protocol-fifteen status request.
    /// A daemon that refuses fifteen is asked in protocol fourteen for the devices alone, and a daemon that refuses
    /// fourteen too has no devices to tell: the answer is empty. The connection is reopened after a refusal, and the
    /// cached format is kept, since every request names its own format. Nothing is an error but a failure that is not a
    /// refusal.
    pub(crate) async fn request_resources(&mut self, client: Client) -> Result<Vec<ResourceStatus>, ClientError> {
        // A daemon that answered the status negotiation in the legacy format does not speak protocol 15: asking again
        // after its answer would be an extra exchange an old daemon may not accept.
        if self.format == Some(ReplyFormat::Legacy) {
            return Ok(Vec::new());
        }
        let command = Command::Status(agent_core::protocol::StatusRequest { target: None });
        match self
            .converse_format(
                client.clone(),
                command.clone(),
                Some(REQUEST_TIMEOUT),
                ReplyFormat::Drain,
            )
            .await
        {
            Ok(_) => return Ok(std::mem::take(&mut self.resources)),
            Err(error) if refused_format(&error) => {
                tracing::debug!(error = %agent_runtime::process::error_chain(&error),
                    "daemon refused protocol fifteen; asking for shared devices in protocol fourteen");
                self.reconnect_keeping_format().await?;
            }
            Err(error) => return Err(error),
        }
        match self
            .converse_format(client, command, Some(REQUEST_TIMEOUT), ReplyFormat::Resources)
            .await
        {
            Ok(_) => Ok(std::mem::take(&mut self.resources)),
            Err(error) if refused_format(&error) => {
                tracing::debug!(error = %agent_runtime::process::error_chain(&error),
                    "daemon refused protocol fourteen; it shows no shared devices");
                self.reconnect_keeping_format().await?;
                Ok(Vec::new())
            }
            Err(error) => Err(error),
        }
    }

    /// Reconnects after a daemon refused a status format, keeping the cached format: every request names its own.
    async fn reconnect_keeping_format(&mut self) -> Result<(), ClientError> {
        let format = self.format;
        *self = Self::connect_with_run(&self.socket, self.run.clone()).await?;
        self.format = format;
        Ok(())
    }

    /// Requests status replies up to protocol 11; delegates to the shared production negotiation for legacy tests.
    #[cfg(test)]
    pub(crate) async fn request_versions(&mut self, client: Client, command: Command) -> Result<Reply, ClientError> {
        let (format, probe_reply) = self.negotiate_through_shares(&client).await?;
        self.finish_status_request(client, command, format, probe_reply).await
    }

    /// Negotiates status formats through protocol 11 (`Shares`), falling back to earlier supported formats.
    async fn negotiate_through_shares(&mut self, client: &Client) -> Result<(ReplyFormat, Option<Reply>), ClientError> {
        let (mut format, mut probe_reply) = self.negotiate_versions(client).await?;
        // A daemon that answered the protocol-eight probe in this call may also speak protocol eleven: only a fresh
        // answer is upgraded, so a cached format is not probed again.
        if format == ReplyFormat::FailedReason
            && probe_reply.is_some()
            && let Some(reply) = self.upgrade_to_shares(client).await?
        {
            format = ReplyFormat::Shares;
            probe_reply = Some(reply);
        }
        Ok((format, probe_reply))
    }

    /// Returns the cached probe reply for an untargeted status command, or sends `command` in `format`.
    async fn finish_status_request(
        &mut self,
        client: Client,
        command: Command,
        format: ReplyFormat,
        probe_reply: Option<Reply>,
    ) -> Result<Reply, ClientError> {
        if matches!(
            &command,
            Command::Status(agent_core::protocol::StatusRequest { target: None })
        ) && let Some(reply) = probe_reply
        {
            return Ok(reply);
        }
        self.converse_format(client, command, Some(REQUEST_TIMEOUT), format)
            .await
    }

    /// Requests executor-aware status, falling back to earlier supported formats.
    pub(crate) async fn request_plan(&mut self, client: Client, command: Command) -> Result<Reply, ClientError> {
        let (format, probe_reply) = self.negotiate_plan(&client).await?;
        if matches!(
            &command,
            Command::Status(agent_core::protocol::StatusRequest { target: None })
        ) && let Some(reply) = probe_reply
        {
            return Ok(reply);
        }
        self.converse_format(client, command, Some(REQUEST_TIMEOUT), format)
            .await
    }

    /// Requests split-aware version-four replies.
    pub(crate) async fn request_split(&mut self, client: Client, command: Command) -> Result<Reply, ClientError> {
        let format = self.negotiate(&client).await?;
        self.converse_format(client, command, Some(REQUEST_TIMEOUT), format)
            .await
    }

    /// Sends a stop request: a run sends it directly so a refusal names the stop, while the human's client negotiates
    /// split-aware replies for the worker stop acknowledgement.
    pub(crate) async fn request_stop(&mut self, client: Client, command: Command) -> Result<Reply, ClientError> {
        let home = self.socket.parent().unwrap_or_else(|| Path::new("."));
        if credentials::is_run(home, &self.run).await? {
            self.converse(client, command, Some(REQUEST_TIMEOUT)).await
        } else {
            self.request_split(client, command).await
        }
    }

    /// Requests swap with protocol ten.
    pub(crate) async fn request_swap(&mut self, client: Client, command: Command) -> Result<Reply, ClientError> {
        self.converse_format(client, command, Some(REQUEST_TIMEOUT), ReplyFormat::Swap)
            .await
    }

    /// Probes version-eight, version-seven, executor and plan formats before falling back to split or legacy replies.
    async fn negotiate_versions(&mut self, client: &Client) -> Result<(ReplyFormat, Option<Reply>), ClientError> {
        self.negotiate_formats(
            client,
            &[
                ReplyFormat::FailedReason,
                ReplyFormat::Versions,
                ReplyFormat::Executor,
                ReplyFormat::Plan,
            ],
        )
        .await
    }

    /// Probes protocol eleven with a status request. A daemon that refuses it keeps the protocol-eight format: the
    /// connection is reopened, as after any refused probe, and `None` is returned.
    async fn upgrade_to_shares(&mut self, client: &Client) -> Result<Option<Reply>, ClientError> {
        let probe = Command::Status(agent_core::protocol::StatusRequest { target: None });
        match self
            .converse_format(client.clone(), probe, Some(REQUEST_TIMEOUT), ReplyFormat::Shares)
            .await
        {
            Ok(reply) => {
                self.format = Some(ReplyFormat::Shares);
                Ok(Some(reply))
            }
            Err(error)
                if matches!(
                    &error,
                    ClientError::Closed
                        | ClientError::WrongAnswer {
                            found: RequestId(0),
                            ..
                        }
                        | ClientError::Refused(Failure {
                            kind: agent_core::protocol::FailureKind::Invalid,
                            ..
                        })
                ) =>
            {
                tracing::debug!(error = %agent_runtime::process::error_chain(&error),
                    "daemon refused protocol eleven; keeping the protocol eight format");
                *self = Self::connect_with_run(&self.socket, self.run.clone()).await?;
                self.format = Some(ReplyFormat::FailedReason);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Probes protocol thirteen with a status request. A daemon that refuses it keeps the protocol-eleven format: the
    /// connection is reopened, as after any refused probe, and `None` is returned.
    async fn upgrade_to_idle_cause(&mut self, client: &Client) -> Result<Option<Reply>, ClientError> {
        let probe = Command::Status(agent_core::protocol::StatusRequest { target: None });
        match self
            .converse_format(client.clone(), probe, Some(REQUEST_TIMEOUT), ReplyFormat::IdleCause)
            .await
        {
            Ok(reply) => {
                self.format = Some(ReplyFormat::IdleCause);
                Ok(Some(reply))
            }
            Err(error)
                if matches!(
                    &error,
                    ClientError::Closed
                        | ClientError::WrongAnswer {
                            found: RequestId(0),
                            ..
                        }
                        | ClientError::Refused(Failure {
                            kind: agent_core::protocol::FailureKind::Invalid,
                            ..
                        })
                ) =>
            {
                tracing::debug!(error = %agent_runtime::process::error_chain(&error),
                    "daemon refused protocol thirteen; keeping the protocol eleven format");
                *self = Self::connect_with_run(&self.socket, self.run.clone()).await?;
                self.format = Some(ReplyFormat::Shares);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Probes executor and plan formats before falling back to split or legacy replies.
    async fn negotiate_plan(&mut self, client: &Client) -> Result<(ReplyFormat, Option<Reply>), ClientError> {
        self.negotiate_formats(client, &[ReplyFormat::Executor, ReplyFormat::Plan])
            .await
    }

    /// Probes `formats` in order before falling back to split or legacy replies.
    async fn negotiate_formats(
        &mut self,
        client: &Client,
        formats: &[ReplyFormat],
    ) -> Result<(ReplyFormat, Option<Reply>), ClientError> {
        if let Some(format) = self.format {
            return Ok((format, None));
        }
        for &format in formats {
            let probe = Command::Status(agent_core::protocol::StatusRequest { target: None });
            match self
                .converse_format_with_format(client.clone(), probe, Some(REQUEST_TIMEOUT), format)
                .await
            {
                Ok((reply, actual)) => {
                    self.format = Some(actual);
                    return Ok((actual, Some(reply)));
                }
                Err(error)
                    if matches!(
                        &error,
                        ClientError::Closed
                            | ClientError::WrongAnswer {
                                found: RequestId(0),
                                ..
                            }
                            | ClientError::Refused(Failure {
                                kind: agent_core::protocol::FailureKind::Invalid,
                                ..
                            })
                    ) =>
                {
                    tracing::debug!(error = %agent_runtime::process::error_chain(&error), ?format,
                        "daemon refused status protocol; reconnecting for an older format");
                    *self = Self::connect_with_run(&self.socket, self.run.clone()).await?;
                }
                Err(error) => return Err(error),
            }
        }
        let format = self.negotiate(client).await?;
        Ok((format, None))
    }

    /// Probes with a read-only status request, so a closed connection never retries a mutating command.
    async fn negotiate(&mut self, client: &Client) -> Result<ReplyFormat, ClientError> {
        if let Some(format) = self.format {
            return Ok(format);
        }
        let probe = Command::Status(agent_core::protocol::StatusRequest { target: None });
        let format = match self
            .converse_format_with_format(client.clone(), probe, Some(REQUEST_TIMEOUT), ReplyFormat::Split)
            .await
        {
            Ok((_, actual)) => actual,
            Err(error)
                if matches!(
                    &error,
                    ClientError::Closed
                        | ClientError::WrongAnswer {
                            found: RequestId(0),
                            ..
                        }
                        | ClientError::Refused(Failure {
                            kind: agent_core::protocol::FailureKind::Invalid,
                            ..
                        })
                ) =>
            {
                // Old peers may reject the tag with request zero, or close it before parsing the request.
                tracing::debug!(error = %agent_runtime::process::error_chain(&error), "legacy daemon refused split protocol; reconnecting once");
                *self = Self::connect_with_run(&self.socket, self.run.clone()).await?;
                ReplyFormat::Legacy
            }
            Err(error) => return Err(error),
        };
        self.format = Some(format);
        Ok(format)
    }

    /// Sends `command` and reads its answer, giving up after `limit` when there is one.
    async fn converse(
        &mut self,
        client: Client,
        command: Command,
        limit: Option<Duration>,
    ) -> Result<Reply, ClientError> {
        self.converse_format(client, command, limit, ReplyFormat::Legacy).await
    }

    /// Uses the selected wire format for both the request and its response.
    async fn converse_format(
        &mut self,
        client: Client,
        command: Command,
        limit: Option<Duration>,
        format: ReplyFormat,
    ) -> Result<Reply, ClientError> {
        self.converse_format_with_format(client, command, limit, format)
            .await
            .map(|(reply, _)| reply)
    }

    /// Uses the selected wire format for the request and returns the reply with the format the daemon's answer
    /// declared.
    async fn converse_format_with_format(
        &mut self,
        client: Client,
        command: Command,
        limit: Option<Duration>,
        format: ReplyFormat,
    ) -> Result<(Reply, ReplyFormat), ClientError> {
        let id = RequestId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let home = self.socket.parent().unwrap_or_else(|| Path::new("."));
        let (client, token) = credentials::select(home, &self.run, client).await?;
        let mut request = Request::new(id, client, command);
        request.token = token;
        let line = request.to_line_for(format)?;
        let conversation = async {
            write_line(&mut self.writer, &line).await?;
            self.read_response(id, format).await
        };
        let response = match limit {
            Some(limit) => match timeout(limit, conversation).await {
                Ok(response) => response?,
                // The elapsed time carries nothing but the fact; the error names how long it was waited.
                Err(_elapsed) => return Err(ClientError::Timeout { waited: limit }),
            },
            None => conversation.await?,
        };
        let (response, actual) = response;
        self.split = response.split;
        self.daemon_versions = response.daemon_versions;
        self.resources = response.resources;
        self.drain_until = response.drain_until;
        match response.result {
            Outcome::Ok { reply } => Ok((reply, actual)),
            Outcome::Error { error } => Err(ClientError::Refused(error)),
        }
    }

    /// Reads frames until the answer to request `id`; events a subscription would send are skipped. Returns the
    /// response with the format its protocol version declares.
    async fn read_response(
        &mut self,
        id: RequestId,
        format: ReplyFormat,
    ) -> Result<(Response, ReplyFormat), ClientError> {
        loop {
            let line = read_line(&mut self.reader, MAX_FRAME_BYTES)
                .await?
                .ok_or(ClientError::Closed)?;
            let (frame, actual) = match format {
                ReplyFormat::Legacy => (Frame::from_line(&line)?, ReplyFormat::Legacy),
                ReplyFormat::Split
                | ReplyFormat::Plan
                | ReplyFormat::Executor
                | ReplyFormat::Versions
                | ReplyFormat::FailedReason
                | ReplyFormat::Swap
                | ReplyFormat::Shares
                | ReplyFormat::Resume
                | ReplyFormat::IdleCause
                | ReplyFormat::Resources
                | ReplyFormat::Drain => Frame::from_line_negotiated_with_format(&line)?,
            };
            match frame {
                Frame::Response(response) if response.id == id => return Ok((response, actual)),
                Frame::Response(response) => {
                    return Err(ClientError::WrongAnswer {
                        expected: id,
                        found: response.id,
                    });
                }
                Frame::Event(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "client/resume_tests.rs"]
mod resume_tests;

#[cfg(test)]
#[path = "client/token_tests.rs"]
mod token_tests;

#[cfg(test)]
#[path = "client/stop_tests.rs"]
mod stop_tests;
