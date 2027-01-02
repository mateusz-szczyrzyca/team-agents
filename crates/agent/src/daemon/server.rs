//! The socket of the daemon: binding it privately, accepting connections and speaking the control protocol on them.
//!
//! A connection reads one request line at a time (bounded), hands it to the owner of the state and writes the answer.
//! A connection that subscribed also gets the events of the owner, until it closes or falls too far behind.

use std::future::pending;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_core::decide::control::{Authority, DecidedBy, Listener};
use agent_core::ids::TeamId;
use agent_core::protocol::{
    Client, Command, Event, EventKind, Failure, FailureKind, Frame, MAX_REQUEST_BYTES, ProtocolError, Reply,
    ReplyFormat, Request, RequestId, Response, TeamSummary,
};
use agent_runtime::process::error_chain;
use agent_runtime::store::Home;
use tokio::io::BufReader;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use super::access::{AccessGate, refused};
use super::owner::Message;
use super::resources::Board;
use crate::lines::{LineError, read_line_into, write_line};

mod actions;

/// How many connections are served at once; a client over the limit waits in the kernel's backlog.
pub(super) const MAX_CONNECTIONS: usize = 64;

/// The mode of the socket: its owner alone may connect.
const SOCKET_MODE: u32 = 0o600;

/// The mode of the directory the socket is made in, so that it is never reachable before its mode is set.
const STAGING_MODE: u32 = 0o700;

/// The name of the socket inside its staging directory.
const STAGED_SOCKET: &str = "s";

/// How long the accept loop waits after a failed `accept` before it tries again.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// Why the socket cannot be made.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ServerError {
    /// The private directory the socket is made in cannot be prepared.
    #[error("cannot prepare the directory {path:?} for the socket")]
    Staging {
        /// The directory.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The socket cannot be bound.
    #[error("cannot bind the socket {path:?}")]
    Bind {
        /// The socket.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The socket cannot be made private or put in place.
    #[error("cannot put the socket in place at {path:?}")]
    Place {
        /// The socket.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
}

/// Binds the socket of `home`, replacing a file a dead daemon left there.
///
/// The caller holds the lock of the home, so no other daemon is using the file. The socket is made in a directory only
/// its owner can enter, given its mode and then renamed into place, so that it is never reachable with another mode.
///
/// # Errors
/// [`ServerError`].
pub(super) async fn bind(home: &Home) -> Result<UnixListener, ServerError> {
    let staging = home.root().join(format!(".socket-{}", std::process::id()));
    bind_at(&staging, &home.socket_file()).await
}

/// Binds the supervisors' socket of `home` in its private directory, replacing a file a dead daemon left there.
///
/// The caller holds the lock of the home. The directory is made private before the socket is put in place, so the
/// socket is never reachable with another mode.
///
/// # Errors
/// [`ServerError`].
pub(super) async fn bind_supervisor(home: &Home) -> Result<UnixListener, ServerError> {
    let directory = home.supervisor_socket_dir();
    prepare_private_directory(&directory).await?;
    let staging = home.root().join(format!(".supervisor-socket-{}", std::process::id()));
    bind_at(&staging, &home.supervisor_socket_file()).await
}

/// Makes `directory` a private directory, creating it when it does not exist.
async fn prepare_private_directory(directory: &Path) -> Result<(), ServerError> {
    let error = |source| ServerError::Staging {
        path: directory.to_path_buf(),
        source,
    };
    match tokio::fs::DirBuilder::new().mode(STAGING_MODE).create(directory).await {
        Ok(()) => {}
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = tokio::fs::metadata(directory).await.map_err(error)?;
            if !metadata.is_dir() {
                return Err(error(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "the path exists and is not a directory",
                )));
            }
        }
        Err(source) => return Err(error(source)),
    }
    tokio::fs::set_permissions(directory, std::fs::Permissions::from_mode(STAGING_MODE))
        .await
        .map_err(error)
}

/// Binds a socket in `staging`, makes it private and renames it to `target`.
async fn bind_at(staging: &Path, target: &Path) -> Result<UnixListener, ServerError> {
    let staging_error = |source| ServerError::Staging {
        path: staging.to_path_buf(),
        source,
    };
    match tokio::fs::remove_dir_all(staging).await {
        Ok(()) => {}
        // The usual case: a directory of a run that ended well is not there.
        Err(source) if source.kind() == io::ErrorKind::NotFound => {}
        Err(source) => return Err(staging_error(source)),
    }
    tokio::fs::DirBuilder::new()
        .mode(STAGING_MODE)
        .create(staging)
        .await
        .map_err(staging_error)?;
    let staged = staging.join(STAGED_SOCKET);
    let placed = bind_staged(&staged, target).await;
    // The directory has done its work, or the attempt failed; either way it goes.
    let removed = tokio::fs::remove_dir_all(staging).await;
    let listener = placed?;
    removed.map_err(staging_error)?;
    Ok(listener)
}

/// Binds `staged`, makes it private and renames it to `target`.
async fn bind_staged(staged: &Path, target: &Path) -> Result<UnixListener, ServerError> {
    let listener = UnixListener::bind(staged).map_err(|source| ServerError::Bind {
        path: staged.to_path_buf(),
        source,
    })?;
    let place_error = |source| ServerError::Place {
        path: target.to_path_buf(),
        source,
    };
    tokio::fs::set_permissions(staged, std::fs::Permissions::from_mode(SOCKET_MODE))
        .await
        .map_err(place_error)?;
    tokio::fs::rename(staged, target).await.map_err(place_error)?;
    Ok(listener)
}

/// Removes the socket of `home` when the daemon ends.
///
/// # Errors
/// The error of the removal, unless the socket is already gone.
pub(super) async fn remove(home: &Home) -> io::Result<()> {
    remove_socket_file(&home.socket_file()).await
}

/// Removes the supervisors' socket of `home` when the daemon ends, keeping its directory: a supervisor container
/// mounts the directory, and a new one made by the next start would leave that mount on a deleted directory (#1285).
///
/// # Errors
/// The error of the removal, unless the socket is already gone.
pub(super) async fn remove_supervisor_socket(home: &Home) -> io::Result<()> {
    remove_socket_file(&home.supervisor_socket_file()).await
}

/// Removes the supervisors' socket of `home` and its directory before a start without supervisors.
///
/// # Errors
/// The error of the removal, unless the socket is already gone or the directory is not empty.
pub(super) async fn remove_supervisor(home: &Home) -> io::Result<()> {
    remove_socket_file(&home.supervisor_socket_file()).await?;
    match tokio::fs::remove_dir(home.supervisor_socket_dir()).await {
        Ok(()) => Ok(()),
        Err(source)
            if matches!(
                source.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(source) => Err(source),
    }
}

/// Removes one socket file, treating an already absent path as success.
async fn remove_socket_file(path: &Path) -> io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        // Gone already is what was wanted.
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(source),
    }
}

/// [`serve_gated`] with a gate that asks for no token: the tests of the accept loop do not send control requests.
#[cfg(test)]
pub(super) async fn serve(listener: UnixListener, inbox: mpsc::Sender<Message>, shutdown: CancellationToken) {
    serve_gated(
        listener,
        inbox,
        Arc::new(AccessGate::unguarded()),
        Listener::Control,
        Arc::new(Board::default()),
        None,
        shutdown,
    )
    .await;
}

/// Accepts connections until `shutdown` is cancelled, then waits for the ones that are open to end; every request is
/// checked by `access` for the `listener` it arrived on before it reaches the owner.
pub(super) async fn serve_gated(
    listener: UnixListener,
    inbox: mpsc::Sender<Message>,
    access: Arc<AccessGate>,
    listener_kind: Listener,
    board: Arc<Board>,
    history_path: Option<PathBuf>,
    shutdown: CancellationToken,
) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        let permit = tokio::select! {
            () = shutdown.cancelled() => break,
            permit = Arc::clone(&permits).acquire_owned() => match permit {
                Ok(permit) => permit,
                // The semaphore is never closed: this does not happen, and the loop would only spin.
                Err(error) => {
                    tracing::error!(
                        event = agent_core::log::LogEvent::DaemonTaskFailed.as_str(),
                        %error,
                        "the connection limit of the daemon is closed"
                    );
                    break;
                }
            },
        };
        let accepted = tokio::select! {
            () = shutdown.cancelled() => break,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, _address)) => {
                let dispatch = tracing::dispatcher::get_default(Clone::clone);
                // Scoped: a connection still open when the daemon ends is dropped with its subscriber.
                connections.spawn(agent_runtime::history::Scoped::new(
                    connection(
                        stream,
                        inbox.clone(),
                        Arc::clone(&access),
                        listener_kind,
                        Arc::clone(&board),
                        history_path.clone(),
                        shutdown.clone(),
                        permit,
                    ),
                    dispatch,
                ));
            }
            Err(error) => {
                // A failed accept (no descriptors left, a client that went away) is not the end of the daemon.
                tracing::warn!(
                    event = agent_core::log::LogEvent::RequestRefused.as_str(),
                    %error,
                    "cannot accept a connection"
                );
                tokio::time::sleep(ACCEPT_RETRY).await;
            }
        }
        reap(&mut connections);
    }
    while let Some(joined) = connections.join_next().await {
        report(joined);
    }
}

/// Collects the connections that have ended, so that a long-lived daemon does not keep their results.
fn reap(connections: &mut JoinSet<()>) {
    while let Some(joined) = connections.try_join_next() {
        report(joined);
    }
}

/// Logs a connection task that panicked.
fn report(joined: Result<(), tokio::task::JoinError>) {
    if let Err(error) = joined {
        tracing::error!(
            event = agent_core::log::LogEvent::DaemonTaskFailed.as_str(),
            error = %error_chain(&error),
            "a connection task failed"
        );
    }
}

/// What a subscribed connection receives.
struct Subscription {
    /// The authenticated supervisor, if this is a supervisor subscription.
    supervisor: Option<agent_core::ids::SupervisorName>,
    /// The team the events are of; every team when `None`.
    team: Option<TeamId>,
    /// The events.
    events: broadcast::Receiver<Event>,
    /// The format selected by the subscribing request.
    format: ReplyFormat,
}

impl Subscription {
    /// Whether this authenticated subscriber receives the event.
    fn wants(&self, event: &EventKind) -> bool {
        if let EventKind::Proposal { by, .. } = event
            && self.supervisor.as_ref() == Some(by)
        {
            return false;
        }
        self.team.as_ref().is_none_or(|team| Some(team) == team_of(event))
    }
}

/// What a connection waited for and got.
enum Step {
    /// A line of the client, or the end or failure of its stream.
    Line(Result<Option<String>, LineError>),
    /// An event for the subscriber, or the end of the subscription.
    Event(Result<Event, broadcast::error::RecvError>),
}

/// The team an event is about.
const fn team_of(kind: &EventKind) -> Option<&TeamId> {
    match kind {
        EventKind::TeamUpdated { summary } => Some(&summary.id),
        EventKind::Proposal { .. } => None,
        EventKind::TeamStarted { team }
        | EventKind::TaskStatus { team, .. }
        | EventKind::RoundOpened { team, .. }
        | EventKind::RoundClosed { team, .. }
        | EventKind::ItemStatus { team, .. }
        | EventKind::RunStarted { team, .. }
        | EventKind::RunEnded { team, .. }
        | EventKind::QuestionAsked { team, .. }
        | EventKind::QuestionAnswered { team, .. }
        | EventKind::PullRequestOpened { team, .. }
        | EventKind::ReviewSubmitted { team, .. }
        | EventKind::GateFinished { team, .. }
        | EventKind::Controlled { team, .. } => Some(team),
    }
}

/// Serves one connection until it ends, `shutdown` is cancelled or the owner is gone. The shutdown ends it wherever it
/// waits, also in a write to a client that does not read.
#[expect(clippy::too_many_arguments, reason = "gate, listener, board, history path")]
async fn connection(
    stream: UnixStream,
    inbox: mpsc::Sender<Message>,
    access: Arc<AccessGate>,
    listener_kind: Listener,
    board: Arc<Board>,
    history_path: Option<PathBuf>,
    shutdown: CancellationToken,
    _permit: OwnedSemaphorePermit,
) {
    tokio::select! {
        () = shutdown.cancelled() => {}
        () = exchange(stream, &inbox, &access, listener_kind, &board, history_path.as_deref()) => {}
    }
}

/// Reads requests and answers them, and forwards the events of a subscription, until the connection ends or the owner
/// is gone.
async fn exchange(
    stream: UnixStream,
    inbox: &mpsc::Sender<Message>,
    access: &AccessGate,
    listener_kind: Listener,
    board: &Board,
    history_path: Option<&Path>,
) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut subscription: Option<Subscription> = None;
    // The part of a request that has come so far: an event that wins the `select!` must not drop it.
    let mut partial = Vec::new();
    loop {
        let step = tokio::select! {
            line = read_line_into(&mut reader, &mut partial, MAX_REQUEST_BYTES) => Step::Line(line),
            event = next_event(&mut subscription) => Step::Event(event),
        };
        let sent = match step {
            Step::Line(Ok(Some(line))) => tokio::select! {
                sent = answer_gated(
                    &line,
                    inbox,
                    access,
                    listener_kind,
                    board,
                    history_path,
                    &mut subscription,
                    &mut write,
                ) => sent,
                () = peer_closed(&reader) => return,
            },
            Step::Line(Ok(None)) => return,
            Step::Line(Err(LineError::TooLong { max })) => {
                let failure = Failure {
                    kind: FailureKind::Invalid,
                    message: format!("the request is longer than {max} bytes"),
                };
                tracing::warn!(
                    event = agent_core::log::LogEvent::RequestRefused.as_str(),
                    reason = %failure.message,
                    "a client request was refused"
                );
                // The stream cannot be told where the next line begins: the answer is the last thing it carries.
                if let Err(error) = respond(&mut write, Response::error(RequestId(0), failure)).await {
                    tracing::debug!(
                        event = agent_core::log::LogEvent::PeerGone.as_str(),
                        %error,
                        "cannot tell a client that its request was too long"
                    );
                }
                return;
            }
            Step::Line(Err(error)) => {
                tracing::debug!(
                    event = agent_core::log::LogEvent::PeerGone.as_str(),
                    %error,
                    "a connection ended with an error"
                );
                return;
            }
            Step::Event(Ok(event)) => forward(subscription.as_ref(), event, &mut write).await,
            Step::Event(Err(error)) => {
                // A subscriber that cannot keep up is let go: it subscribes again and starts from the state.
                tracing::warn!(
                    event = agent_core::log::LogEvent::RequestRefused.as_str(),
                    %error,
                    "a subscription ended"
                );
                return;
            }
        };
        if let Err(error) = sent {
            tracing::debug!(
                event = agent_core::log::LogEvent::PeerGone.as_str(),
                %error,
                "a client went away"
            );
            return;
        }
    }
}

/// Poll interval when unread bytes sit in the kernel receive buffer.
const PEER_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(25);

/// Waits until the peer closes the socket (EOF or read error) without consuming pipelined bytes.
async fn peer_closed(reader: &BufReader<tokio::net::unix::OwnedReadHalf>) {
    let stream: &UnixStream = reader.get_ref().as_ref();
    match stream.ready(tokio::io::Interest::READABLE).await {
        Ok(ready) if ready.is_read_closed() => return,
        Ok(_) => {}
        Err(error) => {
            tracing::debug!(%error, "unix stream readiness failed while watching for peer close");
            return;
        }
    }
    let closed = rustix::event::PollFlags::RDHUP
        | rustix::event::PollFlags::HUP
        | rustix::event::PollFlags::ERR
        | rustix::event::PollFlags::NVAL;
    let zero = rustix::event::Timespec::default();
    loop {
        let mut fds = [rustix::event::PollFd::new(stream, rustix::event::PollFlags::RDHUP)];
        match rustix::event::poll(&mut fds, Some(&zero)) {
            Ok(_) if fds.first().is_some_and(|fd| fd.revents().intersects(closed)) => return,
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => {
                tracing::debug!(%error, "unix stream poll failed while watching for peer close");
                return;
            }
        }
        tokio::time::sleep(PEER_POLL_INTERVAL).await;
    }
}

/// The next event of the subscription; never, for a connection that has none.
async fn next_event(subscription: &mut Option<Subscription>) -> Result<Event, broadcast::error::RecvError> {
    match subscription {
        Some(subscription) => subscription.events.recv().await,
        None => pending().await,
    }
}

/// Sends `event` to the subscriber when it is about a team it follows.
async fn forward(
    subscription: Option<&Subscription>,
    event: Event,
    write: &mut tokio::net::unix::OwnedWriteHalf,
) -> Result<(), LineError> {
    let wanted = subscription.is_some_and(|subscription| subscription.wants(&event.event));
    if !wanted {
        return Ok(());
    }
    match subscription {
        Some(subscription) => send_for(write, &Frame::Event(event), subscription.format).await,
        None => Ok(()),
    }
}

/// The callsite for directly constructed socket request spans.
static SERVER_REQUEST_CALLSITE: tracing::callsite::DefaultCallsite =
    tracing::callsite::DefaultCallsite::new(&SERVER_REQUEST_METADATA);

/// The stable metadata and scope fields of a socket request span.
static SERVER_REQUEST_METADATA: tracing::Metadata<'static> = tracing::Metadata::new(
    "request",
    module_path!(),
    tracing::Level::DEBUG,
    Some(file!()),
    Some(line!()),
    Some(module_path!()),
    tracing::field::FieldSet::new(&["request_id"], tracing::callsite::Identifier(&SERVER_REQUEST_CALLSITE)),
    tracing::metadata::Kind::SPAN,
);

/// Opens a socket request span without consulting the process-wide macro-interest cache.
fn server_request_span() -> tracing::Span {
    agent_runtime::history::ensure_scoped_callsites();
    let fields = SERVER_REQUEST_METADATA.fields();
    let entries: [(&tracing::field::Field, Option<&dyn tracing::field::Value>); 0] = [];
    tracing::Span::new(&SERVER_REQUEST_METADATA, &fields.value_set(&entries))
}

/// [`answer_gated`] with a gate that asks for no token: the framing tests exercise the reply, not the control gate.
#[cfg(test)]
async fn answer(
    line: &str,
    inbox: &mpsc::Sender<Message>,
    subscription: &mut Option<Subscription>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
) -> Result<(), LineError> {
    answer_gated(
        line,
        inbox,
        &AccessGate::unguarded(),
        Listener::Control,
        &Board::default(),
        None,
        subscription,
        write,
    )
    .await
}

/// Reads `line` as a request, has the owner answer it and writes the answer.
#[expect(clippy::too_many_arguments, reason = "gate, listener, board, history path, writer")]
async fn answer_gated(
    line: &str,
    inbox: &mpsc::Sender<Message>,
    access: &AccessGate,
    listener_kind: Listener,
    board: &Board,
    history_path: Option<&Path>,
    subscription: &mut Option<Subscription>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
) -> Result<(), LineError> {
    let span = server_request_span();
    async move {
        let (request, format) = match Request::from_line_negotiated(line) {
            Ok(request) => request,
            Err(error) => {
                let failure = Failure {
                    kind: FailureKind::Invalid,
                    message: refusal_text(&error),
                };
                tracing::warn!(
                    event = agent_core::log::LogEvent::RequestRefused.as_str(),
                    reason = %failure.message,
                    "a client request was refused"
                );
                return respond(write, Response::error(RequestId(0), failure)).await;
            }
        };
        let id = request.id;
        tracing::Span::current().record("request_id", id.0);
        let (authority, action) = match actions::authorize(access, listener_kind, &request, inbox).await {
            Ok(actions::Authorized::Dispatch(authority, action)) => (authority, action),
            Ok(actions::Authorized::Proposed(id)) => {
                return send_for(
                    write,
                    &Frame::Response(Response::ok(request.id, Reply::Proposed { id })),
                    format,
                )
                .await;
            }
            Err(failure) => return send_for(write, &Frame::Response(Response::error(id, failure)), format).await,
        };
        let client = request.client;
        // The answer to a status request tells the daemon's versions: the command shows them before the teams.
        let tells_versions = matches!(request.command, Command::Status(_));
        let result = match request.command {
            Command::Subscribe(subscribe) => subscribe_to(inbox, subscribe.team, subscription, format, &authority)
                .await
                .map(|reply| (reply, None)),
            Command::Answer(request) => {
                let (reply, answer) = oneshot::channel();
                match inbox
                    .send(Message::Answer {
                        client,
                        request,
                        authority,
                        reply,
                    })
                    .await
                {
                    Ok(()) => answer.await.map_err(|_dropped| gone()).and_then(std::convert::identity),
                    Err(_closed) => Err(gone()),
                }
            }
            Command::Stop(request) => {
                let (reply, answer) = oneshot::channel();
                match inbox
                    .send(Message::Stop {
                        client,
                        request,
                        authority,
                        reply,
                    })
                    .await
                {
                    Ok(()) => answer.await.map_err(|_dropped| gone()).and_then(std::convert::identity),
                    Err(_closed) => Err(gone()),
                }
            }
            Command::History(request) => super::history_query::answer(&board.history, history_path, request)
                .await
                .map(|reply| (reply, None)),
            Command::HistoryView(request) => super::history_view::answer(&board.history, history_path, request)
                .await
                .map(|reply| (reply, None)),
            command => match ask(inbox, client, command, authority).await {
                Ok(Asked::Answered(answer)) => answer.map(|reply| (reply, None)),
                Ok(Asked::Dropped) => return Ok(()),
                Err(failure) => Err(failure),
            },
        };
        let result = actions::finish(inbox, action, result).await;
        let response = match result {
            Ok((reply, split)) => {
                let mut response = Response::ok(id, reply);
                response.split = split;
                if tells_versions {
                    attach_status_metadata(&mut response, format, board);
                }
                response
            }
            Err(failure) => Response::error(id, failure),
        };
        send_for(write, &Frame::Response(response), format).await
    }
    .instrument(span)
    .await
}

/// Adds the daemon's crate versions, the shared devices and the end of a restart drain to a status answer, each only
/// where the protocol `format` of the client carries it: older readers would refuse fields they do not know.
fn attach_status_metadata(response: &mut Response, format: ReplyFormat, board: &Board) {
    if !carries_versions(format) {
        return;
    }
    response.daemon_versions = Some(crate::versions::of_this_build());
    if matches!(format, ReplyFormat::Resources | ReplyFormat::Drain) {
        response.resources = board.statuses();
    }
    if format == ReplyFormat::Drain {
        response.drain_until = board.drain_until();
    }
}

/// What a client is told about a line that is not a request.
fn refusal_text(error: &ProtocolError) -> String {
    match error {
        ProtocolError::TooLong { max, .. } => format!("the request is longer than {max} bytes"),
        ProtocolError::UnsupportedVersion(version) => version.to_string(),
        ProtocolError::Malformed { .. } => "the line is not a valid request: send one JSON request per line".to_owned(),
    }
}

/// What the owner did with a request.
enum Asked {
    /// The owner answered: a reply, or a failure it chose.
    Answered(Result<Reply, Failure>),
    /// The owner dropped the request unanswered because it ended while the request was pending (a start that waits
    /// for its checks, for one). The client is not answered either: its connection closes with the daemon, so it
    /// does not get a failure that a racing close would make arrive or not.
    Dropped,
}

/// Puts `command` to the owner and waits for its answer. A channel that is closed means the owner is gone, which
/// [`gone`] tells the client; an answer dropped unsent means the owner ended, see [`Asked::Dropped`].
async fn ask(
    inbox: &mpsc::Sender<Message>,
    client: Client,
    command: Command,
    authority: Authority,
) -> Result<Asked, Failure> {
    let (reply, answer) = oneshot::channel();
    inbox
        .send(Message::Request {
            client,
            command,
            authority,
            reply,
        })
        .await
        .map_err(|_closed| gone())?;
    match answer.await {
        Ok(answer) => Ok(Asked::Answered(answer)),
        Err(_dropped) => Ok(Asked::Dropped),
    }
}

/// Asks the owner for the teams and for the events that follow them.
async fn subscribe_to(
    inbox: &mpsc::Sender<Message>,
    team: Option<TeamId>,
    subscription: &mut Option<Subscription>,
    format: ReplyFormat,
    authority: &Authority,
) -> Result<Reply, Failure> {
    let (reply, answer) = oneshot::channel();
    inbox
        .send(Message::Subscribe {
            team: team.clone(),
            reply,
        })
        .await
        .map_err(|_closed| gone())?;
    let (teams, events): (Vec<TeamSummary>, broadcast::Receiver<Event>) = answer.await.map_err(|_dropped| gone())?;
    *subscription = Some(Subscription {
        supervisor: match DecidedBy::from(authority) {
            DecidedBy::Supervisor { name } => Some(name),
            DecidedBy::Human | DecidedBy::Run { .. } => None,
        },
        team,
        events,
        format,
    });
    Ok(Reply::Subscribed { teams })
}

/// The answer when the owner is not there any more: the daemon is shutting down.
fn gone() -> Failure {
    Failure {
        kind: FailureKind::Internal,
        message: "the daemon is shutting down".to_owned(),
    }
}

/// Writes a response frame.
async fn respond(write: &mut tokio::net::unix::OwnedWriteHalf, response: Response) -> Result<(), LineError> {
    send(write, &Frame::Response(response)).await
}

/// Writes a frame as one line.
async fn send(write: &mut tokio::net::unix::OwnedWriteHalf, frame: &Frame) -> Result<(), LineError> {
    send_for(write, frame, ReplyFormat::Legacy).await
}

/// Writes a frame using the recipient's negotiated version.
async fn send_for(
    write: &mut tokio::net::unix::OwnedWriteHalf,
    frame: &Frame,
    format: ReplyFormat,
) -> Result<(), LineError> {
    let line = frame.to_line_for(format).map_err(|error| {
        // A frame of the daemon's own types cannot fail to encode; if one does, the connection ends.
        LineError::Write(io::Error::new(io::ErrorKind::InvalidData, error))
    })?;
    write_line(write, &line).await
}

/// Whether a status answer in `format` carries the daemon's crate versions: the formats of protocol seven and later do,
/// the older ones do not know the field.
fn carries_versions(format: ReplyFormat) -> bool {
    match format {
        ReplyFormat::Versions
        | ReplyFormat::FailedReason
        | ReplyFormat::Swap
        | ReplyFormat::Shares
        | ReplyFormat::Resume
        | ReplyFormat::IdleCause
        | ReplyFormat::Resources
        | ReplyFormat::Drain => true,
        ReplyFormat::Legacy | ReplyFormat::Split | ReplyFormat::Plan | ReplyFormat::Executor => false,
    }
}

#[cfg(test)]
mod versions_tests {
    use super::{ReplyFormat, carries_versions};

    #[test]
    fn the_formats_of_protocol_seven_and_later_carry_the_versions() {
        let expected = [
            (ReplyFormat::Legacy, false),
            (ReplyFormat::Split, false),
            (ReplyFormat::Plan, false),
            (ReplyFormat::Executor, false),
            (ReplyFormat::Versions, true),
            (ReplyFormat::FailedReason, true),
            (ReplyFormat::Swap, true),
            (ReplyFormat::Shares, true),
        ];
        for (format, carries) in expected {
            assert_eq!(carries_versions(format), carries, "{format:?}");
        }
    }
}

#[cfg(test)]
mod request_span_tests {
    use std::sync::{Arc, Mutex};

    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::{Context, SubscriberExt};
    use tracing_subscriber::registry::LookupSpan;

    use super::{Subscription, answer};

    /// Records the spans around server events.
    #[derive(Clone, Default)]
    struct ServerScopes(Arc<Mutex<Vec<Vec<String>>>>);

    impl<S> Layer<S> for ServerScopes
    where
        S: tracing::Subscriber + for<'lookup> LookupSpan<'lookup>,
    {
        fn on_event(&self, event: &tracing::Event<'_>, context: Context<'_, S>) {
            if event.metadata().target() != "agent::daemon::server" {
                return;
            }
            let spans = context
                .event_scope(event)
                .into_iter()
                .flatten()
                .map(|span| span.name().to_owned())
                .collect();
            self.0.lock().unwrap().push(spans);
        }
    }

    #[tokio::test]
    async fn malformed_request_diagnostics_are_inside_a_request_span() {
        let (_client, server) = tokio::net::UnixStream::pair().unwrap();
        let (_read, mut write) = server.into_split();
        let (inbox, _messages) = tokio::sync::mpsc::channel(1);
        let mut subscription: Option<Subscription> = None;
        let scopes = ServerScopes::default();
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(scopes.clone()));

        answer("not-json", &inbox, &mut subscription, &mut write)
            .with_subscriber(dispatch)
            .await
            .unwrap();

        let events = scopes.0.lock().unwrap();
        assert!(
            events.iter().any(|spans| spans.contains(&"request".to_owned())),
            "server refusal has no request span: {events:?}"
        );
    }

    #[tokio::test]
    async fn peer_closed_observes_disconnect_with_pipelined_bytes_buffered() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (mut client, server) = tokio::net::UnixStream::pair().unwrap();
        let (read, _write) = server.into_split();
        let mut reader = BufReader::new(read);

        client.write_all(b"first\nsecond\n").await.unwrap();
        let mut first = String::new();
        reader.read_line(&mut first).await.unwrap();
        assert_eq!(first, "first\n");
        assert_eq!(reader.buffer(), b"second\n");

        // Still connected: peer_closed must stay pending and leave buffered bytes intact.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), super::peer_closed(&reader))
                .await
                .is_err(),
            "peer_closed returned while client was still connected"
        );
        assert_eq!(reader.buffer(), b"second\n");

        // Peer disconnects while pipelined bytes remain in BufReader: peer_closed must return.
        drop(client);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), super::peer_closed(&reader))
                .await
                .is_ok(),
            "peer_closed did not observe disconnect with pipelined bytes buffered"
        );
    }

    #[tokio::test]
    async fn peer_closed_observes_disconnect_with_kernel_buffered_bytes() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (mut client, server) = tokio::net::UnixStream::pair().unwrap();
        let (read, _write) = server.into_split();
        let mut reader = BufReader::new(read);

        // Leave unread bytes in the kernel receive buffer (never read into BufReader).
        client.write_all(b"pipelined\n").await.unwrap();
        {
            let watcher = super::peer_closed(&reader);
            tokio::pin!(watcher);

            // Still connected: the active watcher must stay pending.
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut watcher)
                    .await
                    .is_err(),
                "peer_closed returned while client was still connected"
            );

            // Peer disconnects while the same watcher is active and bytes remain in the kernel buffer.
            drop(client);
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(2), &mut watcher)
                    .await
                    .is_ok(),
                "peer_closed missed disconnect with unread kernel-buffered bytes"
            );
        }

        // The unread kernel-buffered bytes must remain intact for the reader.
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line, "pipelined\n");
    }
}
#[cfg(test)]
mod history_owner_tests {
    use std::time::Duration;

    use agent_core::history::MaxTextBytes;
    use agent_core::protocol::{
        Client, Command, Frame, HistoryQuery, HistoryRequest, Outcome, Reply, Request, RequestId,
    };
    use agent_runtime::history::HistoryDb;
    use tokio::io::{AsyncBufReadExt, BufReader};

    use super::{AccessGate, Board, Listener, Subscription, answer_gated};

    #[tokio::test]
    async fn history_is_answered_while_the_owner_inbox_is_never_served() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("history.db");
        drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
        let (client, server) = tokio::net::UnixStream::pair().expect("a stream pair");
        let (_read, mut write) = server.into_split();
        let (inbox, _unserved) = tokio::sync::mpsc::channel(1);
        let mut subscription: Option<Subscription> = None;
        let request = Request::new(
            RequestId(1),
            Client::Cli,
            Command::History(HistoryRequest {
                query: HistoryQuery::newest(1),
            }),
        );
        let line = request.to_line().expect("the request encodes");
        tokio::time::timeout(
            Duration::from_secs(10),
            answer_gated(
                &line,
                &inbox,
                &AccessGate::unguarded(),
                Listener::Control,
                &Board::default(),
                Some(path.as_path()),
                &mut subscription,
                &mut write,
            ),
        )
        .await
        .expect("history is answered while the owner inbox is unserved")
        .expect("the answer is written");
        let mut reader = BufReader::new(client);
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut answer))
            .await
            .expect("the answer arrives")
            .expect("the answer is read");
        let Frame::Response(response) = Frame::from_line(&answer).expect("the answer is a frame") else {
            panic!("the answer is not a response: {answer}");
        };
        assert!(
            matches!(
                response.result,
                Outcome::Ok {
                    reply: Reply::History { .. }
                }
            ),
            "the history request is answered: {answer}"
        );
    }
}

#[cfg(test)]
mod proposal_tests;
