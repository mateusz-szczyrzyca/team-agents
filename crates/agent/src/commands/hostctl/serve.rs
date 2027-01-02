//! `agent hostctl serve`: the service that answers the verbs of the host side on its socket. A request is one JSON line
//! and its answer is one JSON line. One request is carried out at a time: a request that comes while another one runs
//! is refused, naming the verb that runs.

use std::collections::HashMap;
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_core::hostctl::{
    HOUR, HostConfig, HostOutcome, HostReply, HostRequest, HostVerb, NOTIFY_PER_HOUR, RateLimit, check_notification,
};
use agent_core::ids::SupervisorName;
use agent_core::local_time::Zone;
use agent_core::log::LogEvent;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedReadHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::task::{JoinError, JoinSet};
use tokio::time::timeout;

pub(super) mod host;
pub(super) mod rebuild;
pub(super) mod restart;
use super::{audit, auth, status};
use rebuild::Settings as RebuildSettings;
use restart::Settings as RestartSettings;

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
/// The most notices of refused restarts in an hour; a refused restart can be asked for at any rate.
const RESTART_REFUSAL_NOTICES_PER_HOUR: usize = 30;
/// The most notices of restarts that ran in an hour, apart from the refusals so that these cannot use it up.
const RESTART_OUTCOME_NOTICES_PER_HOUR: usize = 30;
/// The window of the host's CPU split that a live service reads its `stat` in.
const DEFAULT_SAMPLE_SECONDS: u64 = 1;

/// Which budget of restart notices a notice is charged to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RestartNotice {
    /// A restart that was refused, or never got to run: the force policy, the hourly limit, the slot, or a blocker.
    Refusal,
    /// A restart that ran, and how it ended.
    Outcome,
}
/// How long the notify command may run before it is killed and the notification fails.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(60);

/// Why the service stopped.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ServeError {
    /// Persistent host recovery authority could not be prepared.
    #[error(transparent)]
    Authentication(#[from] auth::AuthError),
    /// `AGENT_HOSTCTL_SAMPLE_SECONDS` is set, and its value is not a whole number of seconds.
    #[error(transparent)]
    SampleSeconds(#[from] SampleValueError),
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
    /// `restarts_per_hour` is too large to be counted, so the restarts cannot be limited.
    #[error("restarts_per_hour cannot be counted")]
    RestartLimit(#[source] std::num::TryFromIntError),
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

/// The outcome and first text line of a supervisor's last status answer written to the room.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StatusSignature {
    /// The answer's outcome.
    outcome: HostOutcome,
    /// The first line of the answer's text, up to the first newline.
    first_line: String,
}

impl StatusSignature {
    /// The signature of `reply`, compared to decide whether a status request's room record changed.
    fn of(reply: &HostReply) -> Self {
        let text = reply.text.as_str();
        let first_line = text.split_once('\n').map_or(text, |(line, _)| line);
        Self {
            outcome: reply.outcome,
            first_line: first_line.to_owned(),
        }
    }
}

/// The last status answer written to the room for a supervisor, ordered by its audit's claim sequence.
#[derive(Debug)]
struct WrittenStatus {
    /// The outcome and first text line written to the room.
    signature: StatusSignature,
    /// The sequence of the status audit that wrote this answer.
    sequence: u64,
}

/// A status audit in flight for a supervisor, ordered by its claim sequence.
#[derive(Debug)]
struct PendingStatus {
    /// The outcome and first text line being audited.
    signature: StatusSignature,
    /// The sequence in which this audit claimed its supervisor's status.
    sequence: u64,
}

/// The status signatures the service remembers per supervisor; only ever changed under one short-lived mutex.
#[derive(Debug, Default)]
struct StatusState {
    /// The outcome and first text line of each supervisor's last status answer written to the room, with its order.
    last_written: HashMap<SupervisorName, WrittenStatus>,
    /// The audits in flight for each supervisor, cleared as each finishes or stops early.
    in_flight: HashMap<SupervisorName, Vec<PendingStatus>>,
    /// The next claim sequence, which orders overlapping audits of one supervisor by when they were claimed.
    next_sequence: u64,
}

impl StatusState {
    /// Whether `signature` for `supervisor` equals its latest status claim, whether written or still in flight.
    fn is_recorded(&self, supervisor: &SupervisorName, signature: &StatusSignature) -> bool {
        self.latest_signature(supervisor)
            .is_some_and(|latest| latest == signature)
    }

    /// The signature of `supervisor`'s highest-sequence status claim, whether written or still in flight.
    fn latest_signature(&self, supervisor: &SupervisorName) -> Option<&StatusSignature> {
        let written = self.last_written.get(supervisor);
        let pending = self
            .in_flight
            .get(supervisor)
            .and_then(|pending| pending.iter().max_by_key(|claim| claim.sequence));
        match (written, pending) {
            (Some(written), Some(pending)) if pending.sequence > written.sequence => Some(&pending.signature),
            (Some(written), _) => Some(&written.signature),
            (None, Some(pending)) => Some(&pending.signature),
            (None, None) => None,
        }
    }

    /// Marks `signature` as in flight for `supervisor` and returns its claim sequence; the caller has checked that it
    /// is not recorded.
    fn claim(&mut self, supervisor: &SupervisorName, signature: &StatusSignature) -> u64 {
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.in_flight
            .entry(supervisor.clone())
            .or_default()
            .push(PendingStatus {
                signature: signature.clone(),
                sequence,
            });
        sequence
    }

    /// Records `signature` as written for `supervisor` and clears the matching in-flight claim. A late audit of an
    /// earlier claim does not overwrite the answer of a newer claim.
    fn written(&mut self, supervisor: &SupervisorName, signature: StatusSignature, sequence: u64) {
        self.remove_in_flight(supervisor, sequence);
        let is_latest = self
            .last_written
            .get(supervisor)
            .is_none_or(|written| sequence >= written.sequence);
        if is_latest {
            self.last_written
                .insert(supervisor.clone(), WrittenStatus { signature, sequence });
        }
    }

    /// Clears the in-flight claim with `sequence` for `supervisor` when its audit did not finish.
    fn abandon(&mut self, supervisor: &SupervisorName, sequence: u64) {
        self.remove_in_flight(supervisor, sequence);
    }

    /// Removes the outstanding claim with `sequence` from `supervisor` and drops an empty claim list.
    fn remove_in_flight(&mut self, supervisor: &SupervisorName, sequence: u64) {
        if let Some(pending) = self.in_flight.get_mut(supervisor) {
            pending.retain(|item| item.sequence != sequence);
            if pending.is_empty() {
                self.in_flight.remove(supervisor);
            }
        }
    }
}

/// A status audit's claim on its supervisor's in-flight signature; dropping it before `written` clears the claim.
struct StatusAuditClaim<'a> {
    /// The service whose status state holds the claim.
    service: &'a Service,
    /// The supervisor whose status signature is in flight.
    supervisor: SupervisorName,
    /// The signature being audited.
    signature: StatusSignature,
    /// The claim sequence that orders this audit against other overlapping status audits.
    sequence: u64,
    /// Whether the audit succeeded and recorded the signature as written.
    committed: bool,
}

impl StatusAuditClaim<'_> {
    /// Records the signature as the last written one and clears its in-flight claim.
    fn written(mut self) {
        let mut state = self.service.statuses.lock().unwrap_or_else(PoisonError::into_inner);
        state.written(&self.supervisor, self.signature.clone(), self.sequence);
        self.committed = true;
    }
}

impl Drop for StatusAuditClaim<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let mut state = self.service.statuses.lock().unwrap_or_else(PoisonError::into_inner);
            state.abandon(&self.supervisor, self.sequence);
        }
    }
}

/// What the connections share: the daemon's socket, the log, and the slot that one request holds.
struct Service {
    /// The `AGENTS_HOME` whose configuration and credentials authenticate requests.
    agents_home: PathBuf,
    /// The daemon's socket: `agent.sock` in its `AGENTS_HOME`.
    daemon_socket: PathBuf,
    /// The log of the requests, beside the socket.
    log: PathBuf,
    /// The slot that a request holds while it is carried out.
    slot: Slot,
    /// The slot that a `host` request holds while it gathers: the report answers without the service-wide slot,
    /// and it runs alone.
    host_slot: Slot,
    /// The units of `hostctl.toml`, which the `host` verbs' services section shows.
    units: Vec<String>,
    /// The image name of `hostctl.toml`: the `live` section looks up its `:latest` tags.
    image: String,
    /// The origin of `hostctl.toml`: the `live` section reads its `main`; `None` when the file names none.
    origin: Option<String>,
    /// The machine's test lock file: `TEST_LOCK_FILE` or `/tmp/.make.command.lck`, read once at boot;
    /// the `test lock` section reads it.
    test_lock: PathBuf,
    /// The memory of the last `sizes` measurement of `AGENTS_HOME`, so the walk runs at most once
    /// every ten minutes.
    sizes: agent_runtime::host_facts::SizesCache,
    /// Where the procfs root is, usually `/proc`; the tests read a fake one. `run` reads it once at boot from
    /// `AGENT_HOSTCTL_PROCFS`, a variable meant for the tests of a spawned service; a live service has it unset.
    procfs: PathBuf,
    /// The window the CPU split takes its two reads of `stat` in, live one second; the tests inject
    /// about 0 through `AGENT_HOSTCTL_SAMPLE_SECONDS`, which `run` reads once here at boot.
    sample: Duration,
    /// The path whose filesystem the disk section shows, live the `AGENTS_HOME`; the tests point it
    /// at a target of their own through `AGENT_HOSTCTL_STATVFS_PATH`, which `run` reads once at boot.
    /// A live service has it unset.
    disk_target: PathBuf,
    /// The moment the service started, stamped once at boot: the `own` service line shows it, not the
    /// moment of the request.
    start: String,
    /// The last room-written and in-flight status signatures per supervisor; a mutex that is never held across an
    /// await.
    statuses: Mutex<StatusState>,
    /// The notify command, its program first; the path of the notification file is its last argument.
    notify: Vec<String>,
    /// What `restart` keeps: the units, the wait for the blockers and the hourly limit of the restarts.
    restart: RestartSettings,
    /// What `rebuild` keeps: the origin, the image and the build command.
    rebuild: RebuildSettings,
    /// The build unit whose stop failed, if one did: no rebuild starts while it may still run.
    stuck: rebuild::StuckUnit,
    /// The directory of the notification files: the socket's directory, which only the owner may enter.
    directory: PathBuf,
    /// The notifications admitted in the last hour; a mutex that is never held across an await.
    limit: Mutex<RateLimit>,
    /// The refusal notices admitted in the last hour; a mutex that is never held across an await.
    refusal_notices: Mutex<RateLimit>,
    /// The outcome notices admitted in the last hour; a mutex that is never held across an await.
    outcome_notices: Mutex<RateLimit>,
    /// How many notification files were made, which keeps their names apart in one service.
    files: AtomicU64,
}

/// The text the report shows for `agent-hostctl`, its own service: the version of this binary, the agent crate's
/// (not agent-core's, #1362), and its start.
fn own_line(service: &Service) -> String {
    format!(
        "agent-hostctl: this service, agent {}, up since {}",
        env!("CARGO_PKG_VERSION"),
        service.start
    )
}

/// The moment `at`, as the zone of the host reads it (`2027-01-01 12:00:00`); UTC, marked, when the zone cannot be
/// found. The service stamps its start with this once at boot, and the report prints whatever that stamped.
fn stamped_start(at: time::UtcDateTime) -> String {
    let zone = Zone::Lookup(offset_at);
    // A clock of year 0 to 9999 is always in range; the fallback names the epoch as UTC if the clock says otherwise.
    match agent_core::state::Timestamp::from_utc(at) {
        Ok(moment) => zone.stamp(moment),
        Err(_too_far) => String::from("1970-01-01 00:00:00 UTC"),
    }
}
/// The machine's offset from UTC at `at`, or nothing when the machine cannot tell it: the zone then shows UTC, marked.
fn offset_at(at: time::OffsetDateTime) -> Option<time::UtcOffset> {
    // A failure is the specified fallback of `Zone::Lookup`, which marks the time as UTC; the reason is not kept.
    time::UtcOffset::local_offset_at(at).ok()
}

/// The notice `serve` logs once at its start when the file still has the removed `clone` key; `None` when it has none.
pub(crate) fn clone_notice(config: &HostConfig) -> Option<String> {
    config.ignored_clone().map(|clone| {
        format!(
            "hostctl.toml still has the removed `clone` key ({clone}): rebuild no longer reads it and fetches from \
             `origin` only; remove the key from hostctl.toml"
        )
    })
}

/// Why the sample window of `AGENT_HOSTCTL_SAMPLE_SECONDS` was refused.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SampleValueError {
    /// The value is no text, so no whole number can be read from it; its bytes show as replacement characters.
    #[error("AGENT_HOSTCTL_SAMPLE_SECONDS={value} is not text")]
    NotText {
        /// The value the environment set, as lossy text of it; the variable carries no secret.
        value: String,
    },
    /// The value is text that is not a whole number of seconds: overflow, invalid digits and the empty value say
    /// why by their cause; the message carries only the value and not the cause again.
    #[error("AGENT_HOSTCTL_SAMPLE_SECONDS={value} is not a whole number of seconds")]
    NotCount {
        /// The value the environment set, as text; the variable carries no secret.
        value: String,
        /// Why the count could not be parsed: overflow or invalid digits, kept as the cause, never repeated.
        #[source]
        source: std::num::ParseIntError,
    },
}

/// The sample window the report's CPU split takes its two reads of `stat` in, from `AGENT_HOSTCTL_SAMPLE_SECONDS`:
/// an unset variable is the live default, a set one names whole seconds. The environment names the window only for
/// the tests of a spawned service; a live service never has it set. An invalid set value is a start error, not a
/// silent fallback.
///
/// # Errors
/// [`SampleValueError`] when the variable is set and its value is not a whole number of seconds.
pub(crate) fn sample_window(seconds: Option<&std::ffi::OsStr>) -> Result<Option<Duration>, SampleValueError> {
    let Some(seconds) = seconds else { return Ok(None) };
    // The displayed value is the error's text and no data the service keeps: a byte that is no text shows as the
    // replacement character, and the variable carries no secret.
    let value = seconds.to_string_lossy().into_owned();
    match seconds.to_str() {
        None => Err(SampleValueError::NotText { value }),
        Some(text) => match text.parse::<u64>() {
            Ok(count) => Ok(Some(Duration::from_secs(count))),
            Err(source) => Err(SampleValueError::NotCount { value, source }),
        },
    }
}

/// Serves the socket of `config` until an error stops the service.
///
/// # Errors
/// [`ServeError`] when the socket cannot be made or accepts no connection, or a connection task fails.
pub(crate) async fn run(config: &HostConfig) -> Result<(), ServeError> {
    if let Some(notice) = clone_notice(config) {
        tracing::warn!("{notice}");
    }
    let socket = config.socket();
    let listener = bind(socket).await?;
    auth::prepare(config.agents_home())?;
    let restart = RestartSettings::from_config(config).map_err(ServeError::RestartLimit)?;
    // The sample environment is read once here at boot and only for the tests of a spawned service; a value the
    // tests did not mean to set stops the service, so it cannot answer with wrong numbers.
    let sample = sample_window(std::env::var_os("AGENT_HOSTCTL_SAMPLE_SECONDS").as_deref())
        .map_err(ServeError::SampleSeconds)?
        .unwrap_or(Duration::from_secs(DEFAULT_SAMPLE_SECONDS));
    let service = Arc::new(Service {
        agents_home: config.agents_home().to_path_buf(),
        daemon_socket: config.agents_home().join(status::SOCKET_FILE),
        log: directory_of(socket)?.join(LOG_FILE),
        slot: Slot::new(),
        host_slot: Slot::new(),
        units: config.units().to_vec(),
        image: config.image().to_owned(),
        origin: config.origin().map(str::to_owned),
        test_lock: std::env::var_os("TEST_LOCK_FILE")
            .map_or_else(|| PathBuf::from("/tmp/.make.command.lck"), PathBuf::from),
        sizes: agent_runtime::host_facts::SizesCache::new(),
        procfs: std::env::var_os("AGENT_HOSTCTL_PROCFS").map_or_else(|| PathBuf::from("/proc"), PathBuf::from),
        sample,
        disk_target: std::env::var_os("AGENT_HOSTCTL_STATVFS_PATH")
            .map_or_else(|| config.agents_home().to_path_buf(), PathBuf::from),
        start: stamped_start(time::UtcDateTime::now()),
        statuses: Mutex::new(StatusState::default()),
        notify: config.notify().to_vec(),
        restart,
        rebuild: RebuildSettings::from_config(config),
        stuck: rebuild::StuckUnit::default(),
        directory: directory_of(socket)?.to_owned(),
        limit: Mutex::new(RateLimit::new(NOTIFY_PER_HOUR, HOUR)),
        refusal_notices: Mutex::new(RateLimit::new(RESTART_REFUSAL_NOTICES_PER_HOUR, HOUR)),
        outcome_notices: Mutex::new(RateLimit::new(RESTART_OUTCOME_NOTICES_PER_HOUR, HOUR)),
        files: AtomicU64::new(0),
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
    let (verb, requester, carried, audit_request) = match read_request(reader).await {
        Ok(None) => return Ok(()),
        Ok(Some((mut request, token))) => {
            let home = service.agents_home.clone();
            let identity = tokio::task::spawn_blocking(move || auth::authenticate(&home, token.as_ref()))
                .await
                .map_err(ServeError::Connection)?;
            match identity {
                Ok(identity) => {
                    let supervisor = match identity {
                        auth::Identity::Supervisor(name) => Some(name),
                        auth::Identity::Host => None,
                    };
                    if let Some(name) = &supervisor {
                        match &mut request {
                            HostRequest::Status { from }
                            | HostRequest::Notify { from, .. }
                            | HostRequest::Restart { from, .. }
                            | HostRequest::Rebuild { from, .. }
                            | HostRequest::Host { from } => {
                                *from = name.to_string();
                            }
                        }
                    }
                    let carried = carry_out(&request, &service).await;
                    (
                        request.verb().name(),
                        request.from().to_owned(),
                        carried,
                        supervisor.map(|name| (name, request)),
                    )
                }
                Err(error) => (
                    request.verb().name(),
                    NO_REQUESTER.to_owned(),
                    Carried::unlogged(failure(&error)),
                    None,
                ),
            }
        }
        Err(error) => (
            INVALID_VERB,
            NO_REQUESTER.to_owned(),
            Carried::unlogged(failure(&error)),
            None,
        ),
    };
    // The log comes before the answer, so a client that has its answer finds the request in the log. A request that
    // logged itself before it acted (a notify) is not logged a second time.
    let reply = if carried.logged {
        carried.reply
    } else {
        match service.record(verb, &requester, carried.reply.outcome).await {
            Ok(()) => carried.reply,
            Err(error) => failure(&error),
        }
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
    // The answer is written first so a hung daemon cannot delay the supervisor's hostctl reply.
    if let Some((name, request)) = audit_request {
        let result = match &request {
            HostRequest::Status { .. } => audit_status(&service, name, &request, &reply).await,
            HostRequest::Notify { .. }
            | HostRequest::Restart { .. }
            | HostRequest::Rebuild { .. }
            | HostRequest::Host { .. } => {
                audit::record(&service.agents_home, &service.daemon_socket, name, &request, &reply).await
            }
        };
        if let Err(error) = result {
            // Host recovery remains available while the daemon and its room are unavailable.
            tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), error = %error,
                "hostctl room audit failed");
        }
    }
    Ok(())
}

/// Writes a supervisor's status answer to the room unless it repeats the last outcome and first text line recorded
/// for that supervisor. A repeated answer is still replied to and logged by the connection, and its room audit is
/// skipped. An answer the daemon read but acknowledged too late counts as written.
///
/// # Errors
/// [`audit::AuditError`] when the room cannot be reached, refuses the host action or cannot authenticate it.
async fn audit_status(
    service: &Service,
    supervisor: SupervisorName,
    request: &HostRequest,
    reply: &HostReply,
) -> Result<(), audit::AuditError> {
    let signature = StatusSignature::of(reply);
    let Some(claim) = claim_status_audit(service, supervisor.clone(), signature) else {
        return Ok(());
    };
    let result = audit::record(&service.agents_home, &service.daemon_socket, supervisor, request, reply).await;
    if matches!(result, Ok(()) | Err(audit::AuditError::Unconfirmed)) {
        // A busy daemon writes an action it has read, only later: writing the next identical status again would
        // repeat the entry. The late acknowledgement is still logged by the caller.
        claim.written();
    }
    result
}

/// Claims the room audit of `signature` for `supervisor` unless it repeats the last written status or an identical
/// audit is already in flight. The status lock is held only to inspect and update the state, never across an await.
fn claim_status_audit(
    service: &Service,
    supervisor: SupervisorName,
    signature: StatusSignature,
) -> Option<StatusAuditClaim<'_>> {
    let mut state = service.statuses.lock().unwrap_or_else(PoisonError::into_inner);
    if state.is_recorded(&supervisor, &signature) {
        return None;
    }
    let sequence = state.claim(&supervisor, &signature);
    Some(StatusAuditClaim {
        service,
        supervisor,
        signature,
        sequence,
        committed: false,
    })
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
async fn read_request(
    reader: OwnedReadHalf,
) -> Result<Option<(HostRequest, Option<agent_core::protocol::ControlToken>)>, RequestError> {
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
    let mut value: serde_json::Value = serde_json::from_str(&line).map_err(RequestError::Parse)?;
    let token = value
        .as_object_mut()
        .and_then(|object| object.remove("token"))
        .map(serde_json::from_value)
        .transpose()
        .map_err(RequestError::Parse)?;
    let request = serde_json::from_value(value).map_err(RequestError::Parse)?;
    Ok(Some((request, token)))
}

/// Carries out `request` while it holds the slot; a request that finds the slot taken is refused, naming the verb that holds it.
async fn carry_out(request: &HostRequest, service: &Service) -> Carried {
    // A requester that is not plain text is refused before anything else. It is not sent to the human, but it is logged:
    // `Carried::unlogged` leaves the record to `serve_connection`, which writes it with the requester escaped by `{:?}`.
    if matches!(request, HostRequest::Restart { .. } | HostRequest::Rebuild { .. })
        && let Err(error) = restart::check_requester(request.from())
    {
        return Carried::unlogged(HostReply {
            outcome: HostOutcome::Failed,
            text: error.to_string(),
        });
    }
    // A host request takes no service-wide slot: it is answered while a restart or rebuild waits, and it runs
    // alone on the host's slot of its own.
    if let HostRequest::Host { .. } = request {
        return host::carry_out(service).await;
    }
    let _guard = match service.slot.try_take(request.verb()) {
        Ok(guard) => guard,
        Err(holder) => {
            let reply = HostReply {
                outcome: HostOutcome::Refused,
                text: format!(
                    "refused: a {} request is running; ask again when it is done",
                    holder.name()
                ),
            };
            // A restart that is refused for the slot is a restart the human is told about, as every restart is.
            let asked = match request {
                HostRequest::Restart { mode, from } => Some((restart::Asked::Restart(*mode), from)),
                HostRequest::Rebuild { from, .. } => Some((restart::Asked::Rebuild, from)),
                HostRequest::Status { .. } | HostRequest::Notify { .. } | HostRequest::Host { .. } => None,
            };
            if let Some((asked, from)) = asked {
                restart::notify_human(asked, from, &reply, RestartNotice::Refusal, service).await;
            }
            return Carried::unlogged(reply);
        }
    };
    match request {
        // A host request returned above, before the service-wide slot was taken: this arm is only
        // here so the match covers every verb of the request type. Its text names the invariant.
        HostRequest::Host { .. } => Carried::unlogged(HostReply {
            outcome: HostOutcome::Failed,
            text: String::from("a host request never waits for the service-wide slot"),
        }),
        HostRequest::Status { .. } => Carried::unlogged(match status::answer(&service.daemon_socket).await {
            status::Answer::Answering(text) | status::Answer::Busy(text) => HostReply {
                outcome: HostOutcome::Done,
                text,
            },
            status::Answer::Silent(text) => HostReply {
                outcome: HostOutcome::Failed,
                text,
            },
        }),
        HostRequest::Notify { title, text, from } => notify(from, title, text, service).await,
        HostRequest::Restart { mode, from } => restart::carry_out(*mode, from, service).await,
        HostRequest::Rebuild { mode, from } => rebuild::carry_out(*mode, from, service).await,
    }
}

/// An answer, and whether its request has already been written to the log: a notify logs itself before its command runs,
/// so that a failure after the command cannot leave the request unlogged.
struct Carried {
    /// The answer to the client.
    reply: HostReply,
    /// True when the log line of the request is already written, so the connection must not write another.
    logged: bool,
}

impl Carried {
    /// An answer whose request is still to be logged by the connection.
    fn unlogged(reply: HostReply) -> Self {
        Self { reply, logged: false }
    }

    /// An answer whose request is already logged.
    fn logged(reply: HostReply) -> Self {
        Self { reply, logged: true }
    }
}

/// Notifies the owner with `title` and `text`: both are checked against their bounds first, then the rate limit admits
/// the notification, then its log line is written, then the notify command runs with the file that holds them.
async fn notify(requester: &str, title: &str, text: &str, service: &Service) -> Carried {
    // A notification outside its bounds fails: retrying it would fail the same way, so it is not a refusal for now.
    if let Err(error) = check_notification(title, text) {
        return Carried::unlogged(HostReply {
            outcome: HostOutcome::Failed,
            text: error.to_string(),
        });
    }
    if !service.admit(Instant::now()) {
        return Carried::unlogged(HostReply {
            outcome: HostOutcome::Refused,
            text: format!(
                "refused: {NOTIFY_PER_HOUR} notifications an hour is the most; ask again when the hour has passed"
            ),
        });
    }
    // The line comes before the command: a request whose line cannot be written does nothing, so a retry cannot send
    // the notification twice.
    if let Err(error) = service
        .record(HostVerb::Notify.name(), requester, HostOutcome::Done)
        .await
    {
        return Carried::unlogged(failure(&error));
    }
    match deliver(title, text, service).await {
        Ok(()) => Carried::logged(HostReply {
            outcome: HostOutcome::Done,
            text: "notified".to_owned(),
        }),
        Err(error) => {
            // The first line said done: a second line gives the outcome, so the log stays true. The client still gets the
            // failure; if this line cannot be written either, the only trace left is the warning.
            if let Err(log_error) = service
                .record(HostVerb::Notify.name(), requester, HostOutcome::Failed)
                .await
            {
                tracing::warn!(
                    error = %agent_runtime::process::error_chain(&log_error),
                    "cannot log the failure of a notify after its line"
                );
            }
            Carried::logged(failure(&error))
        }
    }
}

/// Why a notification could not be delivered.
#[derive(Debug, thiserror::Error)]
pub(super) enum NotifyError {
    /// The notification file cannot be created or written.
    #[error("cannot write the notification file {path:?}")]
    Write {
        /// The file that was being written.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The configured notify command has no program; the configuration refuses that, so this is a guard only.
    #[error("the notify command is empty")]
    NoCommand,
    /// The notify command cannot be started.
    #[error("cannot start the notify command {program:?}")]
    Spawn {
        /// The program that was to run.
        program: String,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The notify command has no process ID after it started, so its process group cannot be stopped on a timeout.
    #[error("the notify command {program:?} has no process ID")]
    NoProcessId {
        /// The program that was started.
        program: String,
    },
    /// The notify command started, but waiting for its end failed.
    #[error("cannot wait for the notify command {program:?}")]
    Wait {
        /// The program that was waited for.
        program: String,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The notify command does not finish within the bound it is given (the service gives [`NOTIFY_TIMEOUT`]); it is
    /// killed with its process group.
    #[error("the notify command {program:?} did not finish within {seconds} seconds")]
    Timeout {
        /// The program that ran too long.
        program: String,
        /// The bound in seconds.
        seconds: u64,
    },
    /// The notify command ends unsuccessfully.
    #[error("the notify command {program:?} failed: {status}")]
    Failed {
        /// The program that failed.
        program: String,
        /// How it ended.
        status: ExitStatus,
    },
}

/// Writes the notification to a new file in the service's directory, runs the notify command with its path and removes
/// the file once the command has ended.
async fn deliver(title: &str, text: &str, service: &Service) -> Result<(), NotifyError> {
    let number = service.files.fetch_add(1, Ordering::Relaxed);
    let path = service
        .directory
        .join(format!("notification-{}-{number}.txt", std::process::id()));
    write_notification(&path, title, text).await?;
    let delivered = run_notify(&service.notify, &path, NOTIFY_TIMEOUT).await;
    // The notification was given to the command already: a file that stays is only a leftover of the directory.
    if let Err(source) = tokio::fs::remove_file(&path).await {
        tracing::warn!(path = %path.display(), error = %source, "cannot remove the notification file");
    }
    delivered
}

/// Creates `path` (it must not exist) and writes the title on its first line, then the text.
async fn write_notification(path: &Path, title: &str, text: &str) -> Result<(), NotifyError> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await
        .map_err(|source| NotifyError::Write {
            path: path.to_owned(),
            source,
        })?;
    let write_failed = |source: io::Error| NotifyError::Write {
        path: path.to_owned(),
        source,
    };
    file.write_all(format!("{title}\n{text}").as_bytes())
        .await
        .map_err(write_failed)?;
    file.flush().await.map_err(write_failed)
}

/// Runs the notify command with `path` as its last argument and waits for it, at most `limit`. The command leads a
/// process group of its own, so that a timeout stops the processes it started as well as the command itself.
pub(super) async fn run_notify(command: &[String], path: &Path, limit: Duration) -> Result<(), NotifyError> {
    let Some((program, arguments)) = command.split_first() else {
        return Err(NotifyError::NoCommand);
    };
    let mut child = tokio::process::Command::new(program);
    child.args(arguments).arg(path).process_group(0).kill_on_drop(true);
    let mut running = child.spawn().map_err(|source| NotifyError::Spawn {
        program: program.clone(),
        source,
    })?;
    let group = process_group_of(&running, program)?;
    let status = match timeout(limit, running.wait()).await {
        // The elapsed time carries nothing beyond the bound, which the timeout error names.
        Err(_elapsed) => {
            stop_group(group, program);
            return Err(NotifyError::Timeout {
                program: program.clone(),
                seconds: limit.as_secs(),
            });
        }
        Ok(status) => status.map_err(|source| NotifyError::Wait {
            program: program.clone(),
            source,
        })?,
    };
    if status.success() {
        Ok(())
    } else {
        Err(NotifyError::Failed {
            program: program.clone(),
            status,
        })
    }
}

/// The process group of a command that was started in a group of its own: the group's ID is the command's process ID.
fn process_group_of(child: &tokio::process::Child, program: &str) -> Result<rustix::process::Pid, NotifyError> {
    child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(|| NotifyError::NoProcessId {
            program: program.to_owned(),
        })
}

/// Kills every process of `group`. A group that has ended already has nothing left to stop; any other failure is logged,
/// because the caller is already returning the timeout.
fn stop_group(group: rustix::process::Pid, program: &str) {
    match rustix::process::kill_process_group(group, rustix::process::Signal::KILL) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => {}
        Err(source) => tracing::warn!(
            program,
            error = %source,
            "cannot stop the processes of a notify command that timed out"
        ),
    }
}

impl Service {
    /// Whether a notification that comes at `now` is admitted by the hourly limit; a refused one is not counted.
    fn admit(&self, now: Instant) -> bool {
        // A poisoned lock still holds a limit whose state is written in whole steps, so the poison is ignored.
        self.limit.lock().unwrap_or_else(PoisonError::into_inner).admit(now)
    }

    /// Whether a restart notice of `kind` that comes at `now` is admitted by the hourly limit of its budget; a refused
    /// one is not counted.
    fn admit_restart_notice(&self, kind: RestartNotice, now: Instant) -> bool {
        let budget = match kind {
            RestartNotice::Refusal => &self.refusal_notices,
            RestartNotice::Outcome => &self.outcome_notices,
        };
        // The same poison rule as `admit`: the limit's state is written in whole steps.
        budget.lock().unwrap_or_else(PoisonError::into_inner).admit(now)
    }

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
