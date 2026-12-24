//! The service's loop: it binds its socket, answers one request per connection, and keeps one request running at a
//! time. A request that asks while another one runs is refused with the verb of the running one.

use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use agent_core::hostctl::{HostConfig, HostOutcome, HostReply, HostRequest, HostVerb, RateLimit, check_notification};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;

use super::HostctlError;
use super::notify;
use super::status;

/// The most bytes a request line may have: a text of the largest size, with every byte escaped, and its title.
const MAX_REQUEST_BYTES: u64 = 64 * 1024;

/// The mode of the directory of the socket: only the owner may enter it.
const DIRECTORY_MODE: u32 = 0o700;

/// The mode of the socket: only the owner may connect.
const SOCKET_MODE: u32 = 0o600;

/// The notifications admitted in an hour.
pub(super) const NOTIFICATIONS_PER_HOUR: usize = 30;

/// The length of the period of the notification limit.
const HOUR: Duration = Duration::from_hours(1);

/// The file the service appends a line to for every request, beside its socket.
pub(super) const LOG_FILE: &str = "hostctl.log";

/// The longest a log line keeps of the free text of a request, in characters.
const FROM_MAX_CHARS: usize = 200;

/// What the connections of the service share: the configuration, the directory of the socket and the state of the
/// request that runs.
pub(super) struct Context {
    /// The configuration the service read when it started.
    config: HostConfig,
    /// The directory of the socket; the notification files and the log are in it.
    directory: PathBuf,
    /// The state that one request at a time and the limits share.
    state: Arc<Mutex<State>>,
    /// Numbers the notification files of this process.
    sequence: std::sync::atomic::AtomicU64,
}

/// The state shared by the connections.
struct State {
    /// The verb that runs now, if one does.
    busy: Option<HostVerb>,
    /// The notifications admitted in the last hour.
    notifications: RateLimit,
}

/// Holds the service's one request slot; it is given back when the request ends, also when it fails.
struct BusyGuard {
    /// The state that holds the slot.
    state: Arc<Mutex<State>>,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        // The state is a plain value that a request leaves consistent, so a poisoned lock is taken as it is: a request
        // that panicked must not keep the slot taken for the rest of the service's life.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.busy = None;
    }
}

/// Runs the service with the configuration at `config_path` until the process is stopped.
///
/// # Errors
/// [`HostctlError`] when the configuration is not valid, the socket cannot be made, or a connection cannot be accepted.
pub(super) async fn serve(config_path: &Path) -> Result<(), HostctlError> {
    let config = super::read_config(config_path)?;
    install_logging()?;
    let directory = socket_directory(&config.socket)?;
    prepare_directory(&directory)?;
    let listener = bind(&config.socket)?;
    let context = Arc::new(Context {
        config,
        directory,
        state: Arc::new(Mutex::new(State {
            busy: None,
            notifications: RateLimit::new(NOTIFICATIONS_PER_HOUR, HOUR),
        })),
        sequence: std::sync::atomic::AtomicU64::new(0),
    });
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted.map_err(|source| HostctlError::Accept { source })?;
                connections.spawn(connection(stream, Arc::clone(&context)));
            }
            Some(joined) = connections.join_next(), if !connections.is_empty() => report(joined),
        }
    }
}

/// Logs how a connection ended when it did not end well: a failure of the exchange, or a task that panicked.
fn report(joined: Result<Result<(), HostctlError>, tokio::task::JoinError>) {
    match joined {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(error = %describe(&error), "hostctl connection failed"),
        Err(error) => tracing::error!(%error, "hostctl connection panicked"),
    }
}

/// Reads one request from a connection, carries it out, answers it and logs it.
async fn connection(stream: UnixStream, context: Arc<Context>) -> Result<(), HostctlError> {
    let socket = context.config.socket.clone();
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader.take(MAX_REQUEST_BYTES));
    let mut line = Vec::new();
    reader
        .read_until(b'\n', &mut line)
        .await
        .map_err(|source| HostctlError::Exchange {
            path: socket.clone(),
            source,
        })?;
    let (verb, from, reply) = match serde_json::from_slice::<HostRequest>(&line) {
        Ok(request) => {
            let (verb, from) = (request.verb(), request.from().to_owned());
            (Some(verb), from, context.answer(request).await)
        }
        Err(source) => (None, String::new(), failed(format!("not a request: {source}"))),
    };
    let verb_name = verb.map_or("invalid", HostVerb::name);
    tracing::info!(verb = verb_name, outcome = ?reply.outcome, "hostctl request answered");
    if let Err(error) = append_log(&context.directory.join(LOG_FILE), verb_name, &from, &reply) {
        // The log is an audit aid: a request that cannot be logged is still answered, and the failure is logged.
        tracing::warn!(error = %describe(&error), "hostctl request not logged");
    }
    let answer = serde_json::to_string(&reply).map_err(|source| HostctlError::Encode { source })?;
    writer
        .write_all(format!("{answer}\n").as_bytes())
        .await
        .map_err(|source| HostctlError::Exchange { path: socket, source })
}

impl Context {
    /// Carries out a request and says what came of it.
    async fn answer(&self, request: HostRequest) -> HostReply {
        match request {
            HostRequest::Status { .. } => self.status().await,
            HostRequest::Notify { title, text, .. } => self.notify(&title, &text).await,
        }
    }

    /// Says what the daemon is and what a restart would cut now; it takes the request slot, so it is not asked while
    /// another request runs.
    async fn status(&self) -> HostReply {
        let _busy = match self.acquire(HostVerb::Status) {
            Ok(busy) => busy,
            Err(running) => return refused(format!("{} is running; ask again when it is done", running.name())),
        };
        match status::report(&self.config.agents_home).await {
            Ok(text) => done(text),
            Err(error) => failed(describe(&error)),
        }
    }

    /// Writes the notification to a file and runs the notify command with its path.
    async fn notify(&self, title: &str, text: &str) -> HostReply {
        if let Err(error) = check_notification(title, text) {
            return failed(error.to_string());
        }
        let _busy = match self.acquire(HostVerb::Notify) {
            Ok(busy) => busy,
            Err(running) => return refused(format!("{} is running; ask again when it is done", running.name())),
        };
        if !self.admit_notification(Instant::now()) {
            return refused(format!(
                "the limit of {NOTIFICATIONS_PER_HOUR} notifications an hour is reached; ask again later"
            ));
        }
        let sequence = self.sequence.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = match notify::write_notification(&self.directory, sequence, title, text) {
            Ok(path) => path,
            Err(error) => return failed(describe(&error)),
        };
        match notify::run_notify_command(&self.config.notify, &path).await {
            Ok(()) => done(format!("notified: {}", path.display())),
            Err(error) => failed(describe(&error)),
        }
    }

    /// Takes the request slot for `verb`, or names the verb that runs now.
    fn acquire(&self, verb: HostVerb) -> Result<BusyGuard, HostVerb> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = state.busy {
            return Err(running);
        }
        state.busy = Some(verb);
        Ok(BusyGuard {
            state: Arc::clone(&self.state),
        })
    }

    /// Admits a notification that comes at `now`, within the limit of the hour.
    fn admit_notification(&self, now: Instant) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.notifications.admit(now)
    }
}

/// The directory that holds the socket: the parent of its path.
fn socket_directory(socket: &Path) -> Result<PathBuf, HostctlError> {
    socket
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| HostctlError::PrepareDirectory {
            path: socket.to_path_buf(),
            source: std::io::Error::new(ErrorKind::InvalidInput, "the socket path has no directory"),
        })
}

/// Makes the directory of the socket, or checks it, with the mode that only the owner may enter.
fn prepare_directory(directory: &Path) -> Result<(), HostctlError> {
    let prepare = |source| HostctlError::PrepareDirectory {
        path: directory.to_path_buf(),
        source,
    };
    std::fs::create_dir_all(directory).map_err(prepare)?;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(DIRECTORY_MODE)).map_err(prepare)
}

/// Binds the socket. A socket left by an earlier service is replaced; any other file is refused, not removed.
fn bind(socket: &Path) -> Result<UnixListener, HostctlError> {
    match std::fs::symlink_metadata(socket) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            std::fs::remove_file(socket).map_err(|source| HostctlError::Bind {
                path: socket.to_path_buf(),
                source,
            })?;
        }
        Ok(_) => {
            return Err(HostctlError::NotASocket {
                path: socket.to_path_buf(),
            });
        }
        Err(source) if source.kind() == ErrorKind::NotFound => {}
        Err(source) => {
            return Err(HostctlError::Bind {
                path: socket.to_path_buf(),
                source,
            });
        }
    }
    let listener = UnixListener::bind(socket).map_err(|source| HostctlError::Bind {
        path: socket.to_path_buf(),
        source,
    })?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(SOCKET_MODE)).map_err(|source| {
        HostctlError::Bind {
            path: socket.to_path_buf(),
            source,
        }
    })?;
    Ok(listener)
}

/// Sends the service's tracing lines to standard error, where the service manager collects them.
fn install_logging() -> Result<(), HostctlError> {
    let subscriber = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).map_err(|source| HostctlError::Tracing { source })
}

/// Appends one line to the log: the time in seconds, the verb, the outcome, who asked and what the answer said.
fn append_log(path: &Path, verb: &str, from: &str, reply: &HostReply) -> Result<(), HostctlError> {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|source| HostctlError::Clock { source })?
        .as_secs();
    let from: String = from.chars().take(FROM_MAX_CHARS).collect();
    let line = format!(
        "{seconds} {verb} {:?} from={from:?} {}\n",
        reply.outcome,
        reply.text.lines().next().unwrap_or_default()
    );
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(SOCKET_MODE)
        .open(path)
        .map_err(|source| HostctlError::Log {
            path: path.to_path_buf(),
            source,
        })?;
    file.write_all(line.as_bytes()).map_err(|source| HostctlError::Log {
        path: path.to_path_buf(),
        source,
    })
}

/// A reply that carries out nothing and gives `text` as the reason.
fn refused(text: String) -> HostReply {
    HostReply {
        outcome: HostOutcome::Refused,
        text,
    }
}

/// A reply that says a request failed, and why.
fn failed(text: String) -> HostReply {
    HostReply {
        outcome: HostOutcome::Failed,
        text,
    }
}

/// A reply that says a request was carried out, and what it did.
fn done(text: String) -> HostReply {
    HostReply {
        outcome: HostOutcome::Done,
        text,
    }
}

/// The error and its causes on one line, each joined with `: `, for a log or a reply.
pub(super) fn describe(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
