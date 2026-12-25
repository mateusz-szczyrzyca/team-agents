//! `agent hostctl serve`: the service that answers the verbs of the host side on its socket. A request is one JSON line
//! and its answer is one JSON line. One request is carried out at a time: a request that comes while another one runs
//! is refused, naming the verb that runs.

use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_core::hostctl::{HostConfig, HostOutcome, HostReply, HostRequest, HostVerb};
use agent_core::log::LogEvent;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedReadHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::task::{JoinError, JoinSet};

use super::status;

#[cfg(test)]
mod tests;

/// The mode of the socket's directory: only the owner may reach the socket.
const DIRECTORY_MODE: u32 = 0o700;
/// The mode of the socket: only the owner may connect to it.
const SOCKET_MODE: u32 = 0o600;
/// How long a client may take to send its request before its connection closes.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest request line read, its newline included; a line that reaches this length without one is refused.
const REQUEST_MAX_BYTES: u64 = 64 * 1024;
/// How many connections are open at once; a connection beyond that is closed at once.
const MAX_CONNECTIONS: usize = 16;
/// The log of the requests, beside the socket.
const LOG_FILE: &str = "hostctl.log";
/// The verb written in the log for a line that is not a request.
const INVALID_VERB: &str = "invalid";
/// The requester written for a line that is not a request.
const NO_REQUESTER: &str = "-";

/// Why the service stopped.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ServeError {
    /// An I/O step on the socket, its directory or the log failed.
    #[error("cannot {action} {path:?}")]
    Socket {
        /// What was being done, in the words of the message.
        action: &'static str,
        /// The file or directory it was done on.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The socket has no directory of its own, which the service must make private.
    #[error("the socket {path:?} needs a directory of its own")]
    NoDirectory {
        /// The socket, as the configuration names it.
        path: PathBuf,
    },
    /// A file that is not a socket is at the socket's path; it is not removed.
    #[error("{path:?} exists and is not a socket")]
    NotASocket {
        /// The path.
        path: PathBuf,
    },
    /// Another hostctl service serves the socket.
    #[error("another hostctl service serves {path:?}")]
    Taken {
        /// The socket.
        path: PathBuf,
    },
    /// A connection task ended by a panic, which stops the service.
    #[error("a connection of the hostctl service failed")]
    Connection(#[source] JoinError),
    /// A reply cannot be encoded as a line.
    #[error("cannot encode a reply")]
    Encode(#[source] serde_json::Error),
}

/// Why a connection did not bring a request.
#[derive(Debug, thiserror::Error)]
enum RequestError {
    /// The line cannot be read from the connection, or none came within [`REQUEST_TIMEOUT`].
    #[error("cannot read the request")]
    Read(#[source] io::Error),
    /// The line is not a request of the verbs the service serves.
    #[error("cannot read the request")]
    Parse(#[source] serde_json::Error),
    /// The line reached the bound before its newline: it is refused whole, never cut short and served.
    #[error("cannot read the request: it is longer than {max} bytes")]
    TooLong {
        /// The bound in bytes that the line exceeded.
        max: u64,
    },
}

/// What the connections share: the daemon's socket, the log, and the slot that one request holds.
struct Service {
    /// The daemon's socket: `agent.sock` in its `AGENTS_HOME`.
    daemon_socket: PathBuf,
    /// The log of the requests, beside the socket.
    log: PathBuf,
    /// The slot that a request holds while it is carried out.
    slot: Slot,
}

/// Serves the socket of `config` until an error stops the service.
///
/// # Errors
/// [`ServeError`] when the socket cannot be made or accepts no connection, or a connection task fails.
pub(crate) async fn run(config: &HostConfig) -> Result<(), ServeError> {
    let socket = config.socket();
    let listener = bind(socket).await?;
    let service = Arc::new(Service {
        daemon_socket: config.agents_home().join(status::SOCKET_FILE),
        log: directory_of(socket)?.join(LOG_FILE),
        slot: Slot::new(),
    });
    let mut connections = JoinSet::new();
    loop {
        // A connection that ends with an error or a panic stops the service as soon as it ends, not at the next client.
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted.map_err(at("accept a connection on", socket))?;
                // The finished ones give their slots back before the cap is checked.
                while let Some(finished) = connections.try_join_next() {
                    finished.map_err(ServeError::Connection)??;
                }
                if connections.len() >= MAX_CONNECTIONS {
                    drop(stream);
                } else {
                    connections.spawn(serve_connection(stream, Arc::clone(&service)));
                }
            }
            Some(finished) = connections.join_next(), if !connections.is_empty() => {
                finished.map_err(ServeError::Connection)??;
            }
        }
    }
}

/// The error of the I/O `action` on the file at `path`, for `map_err`.
fn at(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> ServeError {
    let path = path.to_path_buf();
    move |source| ServeError::Socket { action, path, source }
}

/// The directory of `socket`, which the service makes private and where it keeps its log.
///
/// # Errors
/// [`ServeError::NoDirectory`] when the socket's path has no directory of its own.
fn directory_of(socket: &Path) -> Result<&Path, ServeError> {
    socket
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .ok_or_else(|| ServeError::NoDirectory {
            path: socket.to_path_buf(),
        })
}

/// Binds `socket` in its private directory, replacing a socket that a stopped service left behind.
///
/// # Errors
/// [`ServeError`] when the directory or the socket cannot be made, or another service serves the socket.
async fn bind(socket: &Path) -> Result<UnixListener, ServeError> {
    prepare_directory(directory_of(socket)?).await?;
    let listener = match UnixListener::bind(socket) {
        Err(source) if source.kind() == io::ErrorKind::AddrInUse => {
            replace_stale(socket).await?;
            UnixListener::bind(socket).map_err(at("bind the socket", socket))?
        }
        bound => bound.map_err(at("bind the socket", socket))?,
    };
    tokio::fs::set_permissions(socket, std::fs::Permissions::from_mode(SOCKET_MODE))
        .await
        .map_err(at("make the socket private", socket))?;
    Ok(listener)
}

/// Makes `directory` and its missing parents private: only the owner may enter them.
///
/// # Errors
/// [`ServeError::Socket`] when the directory cannot be made or its mode cannot be set.
async fn prepare_directory(directory: &Path) -> Result<(), ServeError> {
    tokio::fs::DirBuilder::new()
        .recursive(true)
        .mode(DIRECTORY_MODE)
        .create(directory)
        .await
        .map_err(at("prepare the socket directory", directory))?;
    tokio::fs::set_permissions(directory, std::fs::Permissions::from_mode(DIRECTORY_MODE))
        .await
        .map_err(at("prepare the socket directory", directory))
}

/// Removes the socket a stopped service left at `socket`; a live socket and a file that is not a socket stay.
///
/// # Errors
/// [`ServeError`] when the file cannot be inspected or removed, is not a socket, or a service still serves it.
async fn replace_stale(socket: &Path) -> Result<(), ServeError> {
    let metadata = tokio::fs::symlink_metadata(socket)
        .await
        .map_err(at("inspect the file left at the socket", socket))?;
    if !metadata.file_type().is_socket() {
        return Err(ServeError::NotASocket {
            path: socket.to_path_buf(),
        });
    }
    match UnixStream::connect(socket).await {
        Ok(_) => Err(ServeError::Taken {
            path: socket.to_path_buf(),
        }),
        Err(source) if source.kind() == io::ErrorKind::ConnectionRefused => tokio::fs::remove_file(socket)
            .await
            .map_err(at("remove the stale socket", socket)),
        Err(source) => Err(at("inspect the file left at the socket", socket)(source)),
    }
}

/// Carries out the one request of a connection, logs it and writes its answer; a connection without a request is not logged.
///
/// # Errors
/// [`ServeError::Encode`] when the answer cannot be encoded.
async fn serve_connection(stream: UnixStream, service: Arc<Service>) -> Result<(), ServeError> {
    let (reader, mut writer) = stream.into_split();
    let (verb, requester, reply) = match read_request(reader).await {
        Ok(None) => return Ok(()),
        Ok(Some(request)) => {
            let reply = carry_out(&request, &service).await;
            (request.verb().name(), request.from().to_owned(), reply)
        }
        Err(error) => (INVALID_VERB, NO_REQUESTER.to_owned(), failure(&error)),
    };
    // The log comes before the answer, so a client that has its answer finds the request in the log.
    let reply = match service.record(verb, &requester, reply.outcome).await {
        Ok(()) => reply,
        Err(error) => failure(&error),
    };
    tracing::info!(
        verb,
        from = requester.as_str(),
        outcome = outcome_name(reply.outcome),
        "hostctl request"
    );
    let line = format!("{}\n", serde_json::to_string(&reply).map_err(ServeError::Encode)?);
    if let Err(source) = writer.write_all(line.as_bytes()).await {
        // The client left before its answer: nobody is left to tell, and the request is in the log all the same.
        tracing::debug!(event = LogEvent::PeerGone.as_str(), error = %source, "the client left before its answer");
    }
    Ok(())
}

/// The answer that reports `error` as a failure, with its cause chain.
fn failure(error: &dyn std::error::Error) -> HostReply {
    HostReply {
        outcome: HostOutcome::Failed,
        text: agent_runtime::process::error_chain(error),
    }
}

/// Reads the request line of a connection, bounded in length and time.
///
/// # Errors
/// [`RequestError`] when no line comes in time, when it cannot be read, or when it is not a request.
async fn read_request(reader: OwnedReadHalf) -> Result<Option<HostRequest>, RequestError> {
    let mut line = String::new();
    let mut lines = BufReader::new(reader.take(REQUEST_MAX_BYTES));
    let read = tokio::time::timeout(REQUEST_TIMEOUT, lines.read_line(&mut line))
        .await
        .map_err(|_elapsed| io::Error::new(io::ErrorKind::TimedOut, "no request line came in time"))
        .and_then(|read| read)
        .map_err(RequestError::Read)?;
    if read == 0 {
        return Ok(None);
    }
    // The reader stopped at the bound, not at the end of the request: the line is refused whole.
    if !line.ends_with('\n') && lines.get_ref().limit() == 0 {
        return Err(RequestError::TooLong { max: REQUEST_MAX_BYTES });
    }
    serde_json::from_str(&line).map(Some).map_err(RequestError::Parse)
}

/// Carries out `request` while it holds the slot; a request that finds the slot taken is refused, naming the verb that holds it.
async fn carry_out(request: &HostRequest, service: &Service) -> HostReply {
    let _guard = match service.slot.try_take(request.verb()) {
        Ok(guard) => guard,
        Err(holder) => {
            return HostReply {
                outcome: HostOutcome::Refused,
                text: format!(
                    "refused: a {} request is running; ask again when it is done",
                    holder.name()
                ),
            };
        }
    };
    match request {
        HostRequest::Status { .. } => match status::answer(&service.daemon_socket).await {
            status::Answer::Answering(text) => HostReply {
                outcome: HostOutcome::Done,
                text,
            },
            status::Answer::Silent(text) => HostReply {
                outcome: HostOutcome::Failed,
                text,
            },
        },
        HostRequest::Notify { .. } => HostReply {
            outcome: HostOutcome::Failed,
            text: "the verb notify is not served by this build".to_owned(),
        },
    }
}

impl Service {
    /// Appends the line of a request to the log.
    ///
    /// # Errors
    /// [`ServeError::Socket`] when the log cannot be written.
    async fn record(&self, verb: &str, requester: &str, outcome: HostOutcome) -> Result<(), ServeError> {
        // The seconds since the Unix epoch; a clock before the epoch is written as the epoch.
        let when = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let line = format!(
            "{when} verb={verb} from={requester:?} outcome={}\n",
            outcome_name(outcome)
        );
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .await
            .map_err(at("write the hostctl log", &self.log))?;
        file.write_all(line.as_bytes())
            .await
            .map_err(at("write the hostctl log", &self.log))?;
        file.flush().await.map_err(at("write the hostctl log", &self.log))
    }
}

/// The outcome as the log and the tracing line write it.
fn outcome_name(outcome: HostOutcome) -> &'static str {
    match outcome {
        HostOutcome::Done => "done",
        HostOutcome::Refused => "refused",
        HostOutcome::Failed => "failed",
    }
}

/// The single-flight slot: one request holds it while it is carried out.
#[derive(Debug)]
pub(crate) struct Slot {
    /// The verb of the request that holds the slot, when one does.
    running: Mutex<Option<HostVerb>>,
}

/// Holds the slot for one request; dropping it frees the slot.
#[derive(Debug)]
pub(crate) struct SlotGuard<'slot> {
    /// The slot that this guard holds.
    slot: &'slot Slot,
}

impl Slot {
    /// A free slot.
    pub(crate) fn new() -> Self {
        Self {
            running: Mutex::new(None),
        }
    }

    /// Takes the slot for a request of `verb`.
    ///
    /// # Errors
    /// The verb of the request that holds the slot, when another request holds it.
    pub(crate) fn try_take(&self, verb: HostVerb) -> Result<SlotGuard<'_>, HostVerb> {
        // A poisoned lock still holds one `Option` written in one step, so the poison is ignored.
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(holder) = *running {
            return Err(holder);
        }
        *running = Some(verb);
        Ok(SlotGuard { slot: self })
    }
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        *self.slot.running.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}
