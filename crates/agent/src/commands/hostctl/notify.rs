//! `agent hostctl notify`: the client of the notify verb. It sends one notification to the socket of the service, and
//! reports the answer and the exit status the answer earns. The checks, the rate limit and the notify command are the
//! service's (`serve`); the client sends the title and the text as they were given.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use agent_core::hostctl::{HostOutcome, HostReply, HostRequest};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::timeout;

use super::{EXIT_REFUSED, HostctlError};

/// How long the client waits for the answer. The service runs the notify command for at most 60 seconds, so the answer
/// comes within this bound unless the service is stuck.
pub(crate) const ANSWER_TIMEOUT: Duration = Duration::from_secs(90);
/// The `from` the client gives: the service logs it and does nothing else with it.
pub(in crate::commands::hostctl) const FROM: &str = "agent hostctl notify";

/// Why a notification could not be sent to the service or its answer could not be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum NotifyError {
    /// The request cannot be written as one JSON line.
    #[error("cannot encode the notification")]
    Encode(#[source] serde_json::Error),
    /// The socket of the service cannot be reached.
    #[error("cannot reach the hostctl service at {path:?}")]
    Connect {
        /// The socket that was tried.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The request cannot be sent, or the answer cannot be read, on the connection.
    #[error("cannot exchange with the hostctl service at {path:?}")]
    Exchange {
        /// The socket of the connection.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The service does not answer within [`ANSWER_TIMEOUT`].
    #[error("the hostctl service at {path:?} gave no answer within {seconds} seconds")]
    NoAnswer {
        /// The socket of the connection.
        path: PathBuf,
        /// The bound in seconds.
        seconds: u64,
    },
    /// The answer is not a reply of the service: a closed connection gives none, and a line of another form is refused.
    #[error("the answer of the hostctl service is not a reply")]
    Reply(#[source] serde_json::Error),
}

/// Sends a notification with `title` and `text` to the service at `socket`, writes the service's answer to `out` and
/// gives the exit status it earns: 0 when it is done, 75 when it is refused for now, 1 when it failed. The answer must come
/// within `answer_within`, which the caller takes from [`ANSWER_TIMEOUT`].
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(crate) async fn send(
    socket: &Path,
    title: &str,
    text: &str,
    out: &mut impl Write,
    answer_within: Duration,
) -> Result<ExitCode, HostctlError> {
    let request = HostRequest::Notify {
        title: title.to_owned(),
        text: text.to_owned(),
        from: FROM.to_owned(),
    };
    send_request(socket, &request, out, answer_within).await
}

/// Sends `request` to the service at `socket`, writes the service's answer to `out` and gives the exit status it earns:
/// 0 when it is done, 75 when it is refused for now, 1 when it failed. The answer must come within `answer_within`.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(super) async fn send_request(
    socket: &Path,
    request: &HostRequest,
    out: &mut impl Write,
    answer_within: Duration,
) -> Result<ExitCode, HostctlError> {
    send_authenticated(socket, request, None, out, answer_within).await
}

/// Send an optional credential separately from the legacy verb payload.
pub(crate) async fn send_authenticated(
    socket: &Path,
    request: &HostRequest,
    token: Option<&agent_core::protocol::ControlToken>,
    out: &mut impl Write,
    answer_within: Duration,
) -> Result<ExitCode, HostctlError> {
    /// Credential envelope accepted by the upgraded host service.
    #[derive(serde::Serialize)]
    struct Envelope<'a> {
        /// Existing verb-specific wire fields.
        #[serde(flatten)]
        request: &'a HostRequest,
        /// Omitted for legacy installations without a credential.
        #[serde(skip_serializing_if = "Option::is_none")]
        token: Option<&'a str>,
    }
    let payload = Envelope {
        request,
        token: token.map(agent_core::protocol::ControlToken::expose),
    };
    let line = serde_json::to_string(&payload).map_err(|source| HostctlError::Notify(NotifyError::Encode(source)))?;
    let reply = match timeout(answer_within, exchange(socket, &line)).await {
        Ok(reply) => reply.map_err(HostctlError::Notify)?,
        // The elapsed time carries nothing beyond the bound, which the error names.
        Err(_elapsed) => {
            return Err(HostctlError::Notify(NotifyError::NoAnswer {
                path: socket.to_owned(),
                seconds: answer_within.as_secs(),
            }));
        }
    };
    writeln!(out, "{}", reply.text).map_err(HostctlError::Output)?;
    Ok(exit_code(reply.outcome))
}

/// Writes `line` to the service at `socket` and reads its one reply line.
async fn exchange(socket: &Path, line: &str) -> Result<HostReply, NotifyError> {
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|source| NotifyError::Connect {
            path: socket.to_owned(),
            source,
        })?;
    let (reader, mut writer) = stream.into_split();
    let exchange_failed = |source: io::Error| NotifyError::Exchange {
        path: socket.to_owned(),
        source,
    };
    writer
        .write_all(format!("{line}\n").as_bytes())
        .await
        .map_err(exchange_failed)?;
    let mut answer = String::new();
    BufReader::new(reader)
        .read_line(&mut answer)
        .await
        .map_err(exchange_failed)?;
    serde_json::from_str(&answer).map_err(NotifyError::Reply)
}

/// The exit status of an answer: done is 0, refused for now is 75, failed is 1.
fn exit_code(outcome: HostOutcome) -> ExitCode {
    match outcome {
        HostOutcome::Done => ExitCode::SUCCESS,
        HostOutcome::Refused => ExitCode::from(EXIT_REFUSED),
        HostOutcome::Failed => ExitCode::FAILURE,
    }
}
