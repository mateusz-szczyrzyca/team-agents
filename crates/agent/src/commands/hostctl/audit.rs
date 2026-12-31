//! Owner-authenticated room reporting after a host operation has reached its final outcome.
use std::io;
use std::path::Path;
use std::time::Duration;

use agent_core::hostctl::{HostReply, HostRequest};
use agent_core::ids::SupervisorName;
use agent_core::protocol::{Client, Command, Frame, Outcome, Reply, Request, RequestId, RoomRequest};
use agent_core::state::RoomText;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::{Instant, timeout_at};

use super::auth;

/// Bound an unavailable room independently of the host operation's own deadline.
const AUDIT_TIMEOUT: Duration = Duration::from_secs(10);
/// An empty room acknowledgement fits comfortably within this limit.
const REPLY_LIMIT: u64 = 64 * 1024;

/// Failures here are side effects: they must never replace a completed host operation's outcome.
#[derive(Debug, thiserror::Error)]
pub(super) enum AuditError {
    /// No safe, current owner credential could be read.
    #[error("cannot authenticate the host action with the daemon owner")]
    Credential(#[from] auth::AuthError),
    /// The daemon could not be contacted or its response could not be read.
    #[error("cannot exchange the host action with the room")]
    Exchange(#[from] io::Error),
    /// The daemon did not speak the expected protocol.
    #[error("invalid room audit response")]
    Protocol(#[from] agent_core::protocol::ProtocolError),
    /// The typed audit request could not be encoded.
    #[error("cannot encode the host action")]
    Encode(#[from] agent_core::protocol::EncodeError),
    /// The daemon refused the request, or acknowledged another request or command.
    #[error("the daemon did not retain the host action")]
    Refused,
    /// The host action was sent, but the daemon did not acknowledge it within the deadline. A busy daemon still
    /// retains an action it has read, so the entry is taken as written.
    #[error("the daemon read the host action but did not acknowledge it in time")]
    Unconfirmed,
    /// The blocking credential read task could not be joined.
    #[error("cannot run the host action credential read")]
    Blocking(#[source] tokio::task::JoinError),
}

/// Send only verified attribution, using the owner credential read after a possible restart.
pub(super) async fn record(
    home: &Path,
    socket: &Path,
    supervisor: SupervisorName,
    host_request: &HostRequest,
    reply: &HostReply,
) -> Result<(), AuditError> {
    let token_path = home.join("control.token");
    let token = tokio::task::spawn_blocking(move || auth::private_token(&token_path))
        .await
        .map_err(AuditError::Blocking)?
        .map_err(AuditError::Credential)?
        .ok_or(AuditError::Credential(auth::AuthError::Denied))?;
    // Never cut an unredacted credential in half. Oversized output gets an explicit summary;
    // ordinary detail is redacted by the daemon before it is retained.
    let detail = if reply.text.is_empty() {
        None
    } else {
        Some(match RoomText::try_from(reply.text.clone()) {
            Ok(detail) => detail,
            Err(_too_long) => RoomText::try_from("hostctl output exceeds the room detail limit".to_owned())
                .map_err(|_invalid_summary| AuditError::Refused)?,
        })
    };
    let mut request = Request::new(
        RequestId(1),
        Client::Cli,
        Command::Room(RoomRequest::HostAction {
            supervisor,
            verb: host_request.verb(),
            mode: match host_request {
                HostRequest::Restart { mode, .. } => Some(*mode),
                _ => None,
            },
            outcome: reply.outcome,
            detail,
        }),
    );
    request.token = Some(token);
    let line = request.to_line()?;
    // One deadline for both phases. Once the line is sent, an elapsed deadline means a busy daemon, not a lost entry.
    let deadline = Instant::now() + AUDIT_TIMEOUT;
    let elapsed = |_elapsed| io::Error::new(io::ErrorKind::TimedOut, "room audit deadline elapsed");
    let (reader, writer) = timeout_at(deadline, async {
        let stream = UnixStream::connect(socket).await?;
        let (reader, mut writer) = stream.into_split();
        writer.write_all(line.as_bytes()).await?;
        Ok::<_, io::Error>((reader, writer))
    })
    .await
    .map_err(elapsed)??;
    let mut answer = String::new();
    timeout_at(
        deadline,
        BufReader::new(reader.take(REPLY_LIMIT)).read_line(&mut answer),
    )
    .await
    .map_err(|_elapsed| AuditError::Unconfirmed)??;
    drop(writer);
    if !answer.ends_with('\n') {
        return Err(AuditError::Refused);
    }
    match Frame::from_line(&answer)? {
        // The daemon acknowledges a retained host action with `Applied`, as every room write; `Room` is kept
        // for an owner that answers with the room.
        Frame::Response(response)
            if response.id == request.id
                && matches!(
                    response.result,
                    Outcome::Ok {
                        reply: Reply::Applied { .. } | Reply::Room { .. }
                    }
                ) =>
        {
            Ok(())
        }
        _ => Err(AuditError::Refused),
    }
}
