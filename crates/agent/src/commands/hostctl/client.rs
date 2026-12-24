//! The client's side of the service's socket: one request, one reply, each a JSON line.

use std::path::Path;
use std::time::Duration;

use agent_core::hostctl::{HostReply, HostRequest};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::timeout;

use super::HostctlError;

/// The longest the client waits for the service to accept its connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest the client waits for the answer: a notify command may run for a minute, the service waits for it.
const ANSWER_TIMEOUT: Duration = Duration::from_mins(5);

/// The most bytes of an answer the client reads.
const MAX_REPLY_BYTES: u64 = 64 * 1024;

/// Sends `request` to the service on `socket` and gives back its reply.
///
/// # Errors
/// [`HostctlError::Connect`] and [`HostctlError::ConnectTimeout`] when the service does not accept the connection,
/// [`HostctlError::Exchange`] and [`HostctlError::AnswerTimeout`] when the exchange fails or is too slow, and
/// [`HostctlError::BadReply`] when the answer is not a reply.
pub(super) async fn send(socket: &Path, request: &HostRequest) -> Result<HostReply, HostctlError> {
    let stream = match timeout(CONNECT_TIMEOUT, UnixStream::connect(socket)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(source)) => {
            return Err(HostctlError::Connect {
                path: socket.to_path_buf(),
                source,
            });
        }
        Err(_) => {
            return Err(HostctlError::ConnectTimeout {
                path: socket.to_path_buf(),
            });
        }
    };
    let line = serde_json::to_string(request).map_err(|source| HostctlError::Encode { source })?;
    let (reader, mut writer) = stream.into_split();
    let exchange = |source| HostctlError::Exchange {
        path: socket.to_path_buf(),
        source,
    };
    writer
        .write_all(format!("{line}\n").as_bytes())
        .await
        .map_err(exchange)?;
    let mut reader = BufReader::new(reader.take(MAX_REPLY_BYTES));
    let mut answer = Vec::new();
    match timeout(ANSWER_TIMEOUT, reader.read_until(b'\n', &mut answer)).await {
        Ok(read) => read.map_err(exchange)?,
        Err(_) => {
            return Err(HostctlError::AnswerTimeout {
                path: socket.to_path_buf(),
            });
        }
    };
    serde_json::from_slice(&answer).map_err(|source| HostctlError::BadReply { source })
}
