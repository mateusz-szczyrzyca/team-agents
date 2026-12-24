//! `agent hostctl serve`: the service that answers the verbs of the host side on its socket. A request is one JSON line
//! and its answer is one JSON line. One request is carried out at a time: a request that comes while another one runs
//! is refused, naming the verb that runs.

use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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
/// How long a client may take to send its request before its connection is closed.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest request line that is read; a longer one is cut short and fails to parse.
const REQUEST_MAX_BYTES: u64 = 64 * 1024;
/// How many connections are served at once; a connection that comes while this many are open is closed at once.
const MAX_CONNECTIONS: usize = 16;
/// The name of the log of the requests, beside the socket.
const LOG_FILE: &str = "hostctl.log";
/// The verb written in the log for a line that is not a request.
const INVALID_VERB: &str = "invalid";
/// The requester written in the log for a line that is not a request.
const NO_REQUESTER: &str = "-";

/// Why the service stopped.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ServeError {
    /// The directory of the socket cannot be made, or made private.
    #[error("cannot prepare the socket directory {path:?}")]
    Directory {
        /// The directory.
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
    /// The socket cannot be bound.
    #[error("cannot bind the socket {path:?}")]
    Bind {
        /// The socket.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// A file is left at the socket's path, and it cannot be told whether a service still serves it.
    #[error("cannot inspect the file left at the socket {path:?}")]
    Stale {
        /// The socket's path.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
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
    /// The socket cannot be made private.
    #[error("cannot make the socket {path:?} private")]
    Permissions {
        /// The socket.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// A connection cannot be accepted.
    #[error("cannot accept a connection on {path:?}")]
    Accept {
        /// The socket.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// A connection task ended by a panic, which stops the service.
    #[error("a connection of the hostctl service failed")]
    Connection(#[source] JoinError),
    /// A reply cannot be encoded as a line.
    #[error("cannot encode a reply")]
    Encode(#[source] serde_json::Error),
    /// The log of the requests cannot be written.
    #[error("cannot write the hostctl log {path:?}")]
    Log {
        /// The log.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
}

/// Why a connection did not bring a request.
#[derive(Debug, thiserror::Error)]
enum RequestError {
    /// No request line came within [`REQUEST_TIMEOUT`].
    #[error("cannot read the request: none came in time")]
    Late,
    /// The line cannot be read from the connection.
    #[error("cannot read the request")]
    Read(#[source] io::Error),
    /// The line is not a request of the verbs the service serves.
    #[error("cannot read the request")]
    Parse(#[source] serde_json::Error),
}

/// What the connections share: where the daemon is, where the log goes, and the slot that one request holds.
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
/// [`ServeError`] when the socket cannot be made, a connection cannot be accepted, or a connection task fails.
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
        // A finished connection is reaped here: a panic in it stops the service, an error is the service's own.
        while let Some(finished) = connections.try_join_next() {
            finished.map_err(ServeError::Connection)??;
        }
        let (stream, _) = listener.accept().await.map_err(|source| ServeError::Accept {
            path: socket.to_path_buf(),
            source,
        })?;
        if connections.len() >= MAX_CONNECTIONS {
            // Closed at once: the client sees the end of the stream and may ask again later.
            drop(stream);
            continue;
        }
        connections.spawn(serve_connection(stream, Arc::clone(&service)));
    }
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

/// Binds `socket` in its directory, which is made private, and makes the socket itself private. A socket that a
/// stopped service left behind is replaced; a socket that another service still serves is not taken.
///
/// # Errors
/// [`ServeError`] when the directory or the socket cannot be made, or another service serves the socket.
async fn bind(socket: &Path) -> Result<UnixListener, ServeError> {
    prepare_directory(directory_of(socket)?)?;
    let listener = match UnixListener::bind(socket) {
        Ok(listener) => listener,
        Err(source) if source.kind() == io::ErrorKind::AddrInUse => {
            replace_stale(socket).await?;
            UnixListener::bind(socket).map_err(|source| ServeError::Bind {
                path: socket.to_path_buf(),
                source,
            })?
        }
        Err(source) => {
            return Err(ServeError::Bind {
                path: socket.to_path_buf(),
                source,
            });
        }
    };
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(SOCKET_MODE)).map_err(|source| {
        ServeError::Permissions {
            path: socket.to_path_buf(),
            source,
        }
    })?;
    Ok(listener)
}

/// Makes `directory`, and its missing parents, and makes it private: only the owner may enter it.
///
/// # Errors
/// [`ServeError::Directory`] when the directory cannot be made or its mode cannot be set.
fn prepare_directory(directory: &Path) -> Result<(), ServeError> {
    let directory_error = |source: io::Error| ServeError::Directory {
        path: directory.to_path_buf(),
        source,
    };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(DIRECTORY_MODE)
        .create(directory)
        .map_err(directory_error)?;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(DIRECTORY_MODE)).map_err(directory_error)
}

/// Removes the socket that a stopped service left at `socket`. A socket that accepts a connection belongs to a running
/// service, and a file that is not a socket is never removed.
///
/// # Errors
/// [`ServeError`] when the file cannot be inspected or removed, is not a socket, or a service still serves it.
async fn replace_stale(socket: &Path) -> Result<(), ServeError> {
    let stale = |source: io::Error| ServeError::Stale {
        path: socket.to_path_buf(),
        source,
    };
    let metadata = std::fs::symlink_metadata(socket).map_err(stale)?;
    if !metadata.file_type().is_socket() {
        return Err(ServeError::NotASocket {
            path: socket.to_path_buf(),
        });
    }
    match UnixStream::connect(socket).await {
        Ok(_) => Err(ServeError::Taken {
            path: socket.to_path_buf(),
        }),
        Err(source) if source.kind() == io::ErrorKind::ConnectionRefused => std::fs::remove_file(socket).map_err(stale),
        Err(source) => Err(stale(source)),
    }
}

/// Carries out the one request of a connection, logs it and writes its answer. A connection that closes without a
/// request is not a request: nothing is logged or answered.
///
/// # Errors
/// [`ServeError::Encode`] when the answer cannot be encoded, which stops the service.
async fn serve_connection(stream: UnixStream, service: Arc<Service>) -> Result<(), ServeError> {
    let (reader, mut writer) = stream.into_split();
    let (verb, requester, reply) = match read_request(reader).await {
        Ok(None) => return Ok(()),
        Ok(Some(request)) => {
            let reply = carry_out(&request, &service).await;
            (request.verb().name(), request.from().to_owned(), reply)
        }
        Err(error) => (
            INVALID_VERB,
            NO_REQUESTER.to_owned(),
            HostReply {
                outcome: HostOutcome::Failed,
                text: agent_runtime::process::error_chain(&error),
            },
        ),
    };
    // The log is written before the answer, so that a client that has its answer finds the request in the log.
    let reply = match service.record(verb, &requester, reply.outcome).await {
        Ok(()) => reply,
        Err(error) => HostReply {
            outcome: HostOutcome::Failed,
            text: agent_runtime::process::error_chain(&error),
        },
    };
    let mut line = serde_json::to_string(&reply).map_err(ServeError::Encode)?;
    line.push('\n');
    if let Err(source) = writer.write_all(line.as_bytes()).await {
        // The client left before its answer: nobody is left to tell, and the request is in the log all the same.
        tracing::debug!(
            event = LogEvent::PeerGone.as_str(),
            error = %source,
            "the client of hostctl went away before its answer"
        );
    }
    Ok(())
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
        .map_err(|_elapsed| RequestError::Late)?
        .map_err(RequestError::Read)?;
    if read == 0 {
        return Ok(None);
    }
    serde_json::from_str(&line).map(Some).map_err(RequestError::Parse)
}

/// Carries out `request` while it holds the slot. A request that finds the slot taken is refused, and the answer names
/// the verb that holds it.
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
        HostRequest::Status { .. } => status_reply(service).await,
        HostRequest::Notify { .. } => HostReply {
            outcome: HostOutcome::Failed,
            text: "the verb notify is not served by this build".to_owned(),
        },
    }
}

/// The answer to a status request: what the daemon says about itself, or why it does not say it.
async fn status_reply(service: &Service) -> HostReply {
    let answer = status::answer(&service.daemon_socket).await;
    HostReply {
        outcome: if answer.answering {
            HostOutcome::Done
        } else {
            HostOutcome::Failed
        },
        text: answer.text,
    }
}

impl Service {
    /// Appends the line of a request to the log.
    ///
    /// # Errors
    /// [`ServeError::Log`] when the log cannot be written.
    async fn record(&self, verb: &str, requester: &str, outcome: HostOutcome) -> Result<(), ServeError> {
        let line = log_line(unix_seconds(), verb, requester, outcome);
        append_line(&self.log, &line).await.map_err(|source| ServeError::Log {
            path: self.log.clone(),
            source,
        })
    }
}

/// The line of a request in the log: when it came, its verb, who asked as the request says it (quoted, so that a
/// newline in it cannot split the line), and the outcome.
fn log_line(at: u64, verb: &str, requester: &str, outcome: HostOutcome) -> String {
    format!("{at} verb={verb} from={requester:?} outcome={}", outcome_name(outcome))
}

/// The outcome as the log writes it.
fn outcome_name(outcome: HostOutcome) -> &'static str {
    match outcome {
        HostOutcome::Done => "done",
        HostOutcome::Refused => "refused",
        HostOutcome::Failed => "failed",
    }
}

/// The seconds since the Unix epoch, for the log. A clock that is before the epoch is written as the epoch.
fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Appends `line` and a newline to the file at `path`, which is created when it is missing.
///
/// # Errors
/// The I/O error of opening, writing or flushing the file.
async fn append_line(path: &Path, line: &str) -> io::Result<()> {
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await?;
    file.write_all(format!("{line}\n").as_bytes()).await?;
    file.flush().await
}

/// The single-flight slot: one request holds it while it is carried out. A request that finds it taken is refused
/// with the verb of the request that holds it.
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
        let mut running = self.lock();
        if let Some(holder) = *running {
            return Err(holder);
        }
        *running = Some(verb);
        Ok(SlotGuard { slot: self })
    }

    /// The lock of the slot. A poisoned lock still holds the slot's state, a single `Option` written in one step, so the
    /// poison is ignored on purpose.
    fn lock(&self) -> MutexGuard<'_, Option<HostVerb>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        *self.slot.lock() = None;
    }
}
