//! The loop of `agent supervise`: follows daemon events, notifications and the clock, feeds `agent_core::supervise`,
//! and runs the model through a [`ModelRun`].

use agent_core::{
    ids::RoundId,
    protocol::{ControlToken, EventKind},
    state::{RoundEnd, Timestamp},
    status::ItemStatus,
    supervise::{Limits, Step, Supervision, WakeEvent, stall},
};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    future::Future,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};
use tokio::{sync::mpsc, task, time::Instant};

use super::{
    model::ModelError,
    socket::{LinkError, RoomTurnSession, SupervisorLink, parse_wait_line},
};
use crate::commands::hostctl::{self, EXIT_REFUSED, HostctlError, notify};

/// How often the loop checks a held-back queue, polls the room for a turn and retries the daemon link. A room poll
/// that gets no answer also counts toward [`SILENT_AFTER`], so a silent daemon is noticed without a status request.
const POLL_EVERY: Duration = Duration::from_secs(30);
/// How often the daemon is asked for its status to check that it still answers (owner 30.12: every five minutes;
/// questions come at once on the subscription and the room poll notices silence earlier).
const PROBE_EVERY: Duration = Duration::from_mins(5);
/// How often open rounds are polled for stalls: a status and a show per open round, so as rarely as the probe.
const STALL_POLL_EVERY: Duration = Duration::from_mins(5);
/// How often the notifications directory is scanned: a new notification wakes the supervisor within this time. A
/// local directory read, no request to the daemon.
const NOTICE_SCAN_EVERY: Duration = Duration::from_secs(5);
/// The period of the hourly tick that wakes the supervisor even when nothing else happened.
const TICK_EVERY: Duration = Duration::from_mins(60);
/// How long the daemon may stay unresponsive before the supervisor is woken about it (once per outage).
const SILENT_AFTER: Duration = Duration::from_mins(2);
/// How many events may wait between the subscription reader and the loop before the reader waits.
const FEED_CAPACITY: usize = 64;
/// The title of the one notice the human gets when the hourly limit holds the queue back.
const LIMITED_TITLE: &str = "supervisor limited";
/// The text of the one notice the human gets when the hourly limit holds the queue back.
const LIMITED_TEXT: &str = "The supervisor has used its runs for this hour; its events wait for the next one.";
/// How long a silent daemon has for the systemd restart to bring it back before the supervisor revives it.
const REVIVE_GRACE: Duration = Duration::from_mins(2);
/// How long the supervisor waits before asking a busy host helper for the daemon's status again.
const STATUS_BUSY_RETRY: Duration = POLL_EVERY;
/// The first wait before retrying an outage notice the host helper refused for now.
const NOTICE_RETRY_FIRST: Duration = Duration::from_secs(30);
/// The longest wait between two tries of the outage notice.
const NOTICE_RETRY_MAX: Duration = Duration::from_mins(5);
/// How long shutdown waits for a pending dead-daemon watch before aborting it.
const SHUTDOWN_WATCH_TIMEOUT: Duration = Duration::from_mins(3);
/// The text of the notice when the supervisor restarted the silent daemon through the host helper.
const REVIVED_TEXT: &str =
    "The daemon did not answer for two more minutes; the supervisor restarted it through the host helper.";
/// The text of the notice when the restart request through the host helper did not succeed.
const REVIVE_FAILED_TEXT: &str = "The daemon did not answer for two more minutes; the supervisor asked the host helper to restart it, and the request did not succeed.";
/// The text of the notice when the supervisor has no `revive` permission to restart the silent daemon.
const NOT_REVIVED_TEXT: &str =
    "The daemon did not answer for two more minutes and the supervisor has no `revive` permission to restart it.";
/// Why the loop ended with an error.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LoopError {
    /// The loop could not connect to the daemon or subscribe to its events.
    #[error("the supervisor cannot follow the daemon's events")]
    #[cfg_attr(not(test), expect(dead_code, reason = "only wake_loop reports it in tests"))]
    Link(#[source] LinkError),
    /// A model run failed; the loop stops so the unit's restart shows the failure.
    #[error("the supervisor's model run failed")]
    Run(#[source] RunFailure),
    /// A spawned model run task did not finish cleanly.
    #[error("the supervisor's model run task ended abnormally")]
    RunJoin(#[source] tokio::task::JoinError),
    /// The background daemon reader task did not finish cleanly.
    #[error("the supervisor's daemon reader task ended abnormally")]
    ReaderJoin(#[source] tokio::task::JoinError),
    /// The notifications directory could not be read.
    #[error("cannot read the notifications directory {0:?}")]
    Notifications(PathBuf, #[source] io::Error),
    /// The notice to the human could not be sent.
    #[error("cannot notify the human that the supervisor is limited")]
    Notify(#[source] HostctlError),
    /// The service that carries the notice to the human did not file it.
    #[error("the service did not file the notice that the supervisor is limited")]
    NoticeRefused,
}
/// Why one model run failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RunFailure {
    /// The model run is not built yet: kept for unit tests of the stub runner.
    #[error("the supervisor's model run is not implemented")]
    #[cfg_attr(not(test), expect(dead_code, reason = "tested directly in supervise::tests"))]
    NotImplemented,
    /// Preparing, launching, or waiting for the sandboxed model run failed.
    #[error("the supervisor's sandboxed model run failed")]
    Model(#[from] ModelError),
}
/// One model run of a supervisor, started with the events that woke it.
pub(crate) trait ModelRun: Send + Sync + 'static {
    /// Runs the model once with `events`, and returns when the run ends.
    fn run(&self, events: Vec<WakeEvent>) -> impl Future<Output = Result<(), RunFailure>> + Send;
    /// Supplies authenticated room access to runners that carry room assignments.
    fn run_with_room(
        &self,
        events: Vec<WakeEvent>,
        _room: Option<RoomTurnSession>,
    ) -> impl Future<Output = Result<(), RunFailure>> + Send {
        self.run(events)
    }
}
/// Stub model run that refuses every start; kept for unit tests.
#[cfg_attr(not(test), expect(dead_code, reason = "tested directly in supervise::tests"))]
pub(crate) struct NotImplementedRun;
impl ModelRun for NotImplementedRun {
    fn run(&self, _events: Vec<WakeEvent>) -> impl Future<Output = Result<(), RunFailure>> + Send {
        std::future::ready(Err(RunFailure::NotImplemented))
    }
}
pub(crate) use agent_core::config::Revive;
/// The host side of the supervisor: the notification, status and restart verbs of `agent hostctl`.
pub(crate) trait Host: Send + Sync + 'static {
    /// The supervisor's name when the host knows it, for the human's notice and the host helper's log.
    fn supervisor_name(&self) -> Option<&str> {
        None
    }
    /// Sends `title` and `text` to the human; success means the notice was filed.
    fn notify(&self, title: &str, text: &str) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send;
    /// Asks the host helper for the daemon's status; success means the daemon answered.
    fn status(&self) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send;
    /// Asks the host helper to restart the daemon's units.
    fn restart(&self) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send;
}
/// Tells the human, through the host side of the supervisor, that the hourly limit holds the queue back.
pub(crate) trait Notify: Send + Sync + 'static {
    /// Sends `title` and `text` to the human; success means the notice was filed.
    fn notify(&self, title: &str, text: &str) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send;
}
/// A silent host used by [`wake_loop`] in tests.
#[cfg_attr(not(test), expect(dead_code, reason = "only wake_loop uses it in tests"))]
struct Quiet;
impl Host for Quiet {
    fn notify(&self, _title: &str, _text: &str) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send {
        std::future::ready(Ok(ExitCode::SUCCESS))
    }
    fn status(&self) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send {
        std::future::ready(Ok(ExitCode::SUCCESS))
    }
    fn restart(&self) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send {
        std::future::ready(Ok(ExitCode::SUCCESS))
    }
}
/// Adapts a notifier that only sends notices to the host interface; its status answers and restarts succeed silently.
struct NotifyOnly<N>(Arc<N>);
impl<N: Notify> Host for NotifyOnly<N> {
    fn notify(&self, title: &str, text: &str) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send {
        self.0.notify(title, text)
    }
    fn status(&self) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send {
        std::future::ready(Ok(ExitCode::SUCCESS))
    }
    fn restart(&self) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send {
        std::future::ready(Ok(ExitCode::SUCCESS))
    }
}
/// The host helper of the command: `agent hostctl status`, `restart` and `notify` through the hostctl socket.
pub(crate) struct HostClient {
    /// The socket of the hostctl service.
    socket: PathBuf,
    /// How many minutes a restart waits for the blockers to clear.
    wait_minutes: u32,
    /// The supervisor's name, named in the host helper's log and the human's notice.
    name: String,
    /// The directory holding this supervisor's private credential; `None` keeps the legacy tokenless transport.
    credential_directory: Option<PathBuf>,
}
impl HostClient {
    /// Creates a host client for `socket`, the configured restart wait and the supervisor `name`.
    pub(crate) fn new(socket: PathBuf, wait_minutes: u32, name: String) -> Self {
        Self {
            socket,
            wait_minutes,
            name,
            credential_directory: None,
        }
    }
    /// Names the directory of the supervisor's private credential, where the credential of every request is read.
    pub(crate) fn credential_directory(mut self, directory: PathBuf) -> Self {
        self.credential_directory = Some(directory);
        self
    }
    /// Reads the current supervisor credential, failing closed when a configured directory has none.
    fn credential(&self) -> Result<Option<ControlToken>, HostctlError> {
        match &self.credential_directory {
            Some(directory) => hostctl::supervisor_token(directory).map(Some),
            None => Ok(None),
        }
    }
}
impl Host for HostClient {
    fn supervisor_name(&self) -> Option<&str> {
        Some(&self.name)
    }
    async fn notify(&self, title: &str, text: &str) -> Result<ExitCode, HostctlError> {
        let token = self.credential()?;
        match token {
            Some(token) => {
                let request = agent_core::hostctl::HostRequest::Notify {
                    from: format!("supervisor {}", self.name),
                    title: title.to_owned(),
                    text: text.to_owned(),
                };
                notify::send_authenticated(
                    &self.socket,
                    &request,
                    Some(&token),
                    &mut Vec::new(),
                    notify::ANSWER_TIMEOUT,
                )
                .await
            }
            None => notify::send(&self.socket, title, text, &mut Vec::new(), notify::ANSWER_TIMEOUT).await,
        }
    }
    async fn status(&self) -> Result<ExitCode, HostctlError> {
        let token = self.credential()?;
        match token {
            Some(token) => hostctl::status_daemon_authenticated(&self.socket, &token, &mut Vec::new()).await,
            None => hostctl::status_daemon(&self.socket, &mut Vec::new()).await,
        }
    }
    async fn restart(&self) -> Result<ExitCode, HostctlError> {
        let from = format!("supervisor {}", self.name);
        let token = self.credential()?;
        match token {
            Some(token) => {
                hostctl::restart_daemon_authenticated(&self.socket, self.wait_minutes, &from, &token, &mut Vec::new())
                    .await
            }
            None => hostctl::restart_daemon(&self.socket, self.wait_minutes, &from, &mut Vec::new()).await,
        }
    }
}
/// The wake-up of a daemon event, or `None` when the event wakes no supervisor.
#[must_use]
pub(crate) fn wake_of(kind: &EventKind) -> Option<WakeEvent> {
    match kind {
        EventKind::Proposal { id, command, .. } => Some(WakeEvent::Proposal {
            id: id.clone(),
            command: command.clone(),
        }),
        EventKind::QuestionAsked { .. } => Some(WakeEvent::Question),
        EventKind::RoundClosed {
            how: RoundEnd::Merged, ..
        }
        | EventKind::ItemStatus {
            status: ItemStatus::Done,
            ..
        } => Some(WakeEvent::Merge),
        EventKind::TeamStarted { .. }
        | EventKind::TeamUpdated { .. }
        | EventKind::TaskStatus { .. }
        | EventKind::RoundOpened { .. }
        | EventKind::RoundClosed { .. }
        | EventKind::ItemStatus { .. }
        | EventKind::RunStarted { .. }
        | EventKind::RunEnded { .. }
        | EventKind::QuestionAnswered { .. }
        | EventKind::PullRequestOpened { .. }
        | EventKind::ReviewSubmitted { .. }
        | EventKind::GateFinished { .. }
        | EventKind::Controlled { .. } => None,
    }
}
/// Aborts a spawned task if its owner future is dropped before joining it.
struct AbortOnDrop<T>(
    /// Owned task handle until taken for explicit joining.
    Option<task::JoinHandle<T>>,
);
impl<T> AbortOnDrop<T> {
    /// Aborts the task if still owned and awaits its exit, logging any non-cancellation failure.
    async fn abort_and_join(&mut self, context: &'static str) {
        if let Some(handle) = self.0.take() {
            handle.abort();
            if let Err(err) = handle.await
                && !err.is_cancelled()
            {
                tracing::warn!(error = %err, "{context}");
            }
        }
    }
}
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}
/// The supervision state of one supervisor and its active model run.
struct Wakeups<R: ModelRun, H: Host> {
    /// The queue, the limits and the runs of the last hour.
    supervision: Supervision,
    /// The model run that each start calls.
    runner: Arc<R>,
    /// Tells the human once when the hourly limit holds the queue back.
    host: Arc<H>,
    /// The origin of the times `supervision` is given.
    clock: Instant,
    /// The active model run, aborted on drop if the loop is cancelled.
    running: AbortOnDrop<Result<(), RunFailure>>,
    /// The room assignment waiting for the event queue.
    queued_turn: Option<agent_core::state::RoomId>,
    /// Authentication for refreshing and acknowledging a queued room part.
    room: Option<RoomTurnSession>,
    /// The room assignment already carried by the active run.
    active_turn: Option<agent_core::state::RoomId>,
}
impl<R: ModelRun, H: Host> Wakeups<R, H> {
    /// Creates supervision state with `limits`, `runner` and `host`.
    fn new(limits: Limits, runner: Arc<R>, host: Arc<H>) -> Self {
        Self {
            supervision: Supervision::new(limits),
            runner,
            host,
            clock: Instant::now(),
            running: AbortOnDrop(None),
            queued_turn: None,
            room: None,
            active_turn: None,
        }
    }
    /// Records a wake-up and acts on the resulting step.
    async fn offer(&mut self, wake: WakeEvent) -> Result<(), LoopError> {
        let step = self.supervision.offer(self.clock.elapsed(), wake);
        self.dispatch(step).await
    }
    /// Offers a room assignment without bypassing the event queue.
    async fn offer_turn(&mut self, first: agent_core::state::RoomId) -> Result<(), LoopError> {
        if self.active_turn.as_ref() == Some(&first) {
            return Ok(());
        }
        self.queued_turn = Some(first);
        self.offer(WakeEvent::Room).await
    }
    /// Acts on `step`: spawns a run in the background, notifies the human once, or waits.
    async fn dispatch(&mut self, step: Step) -> Result<(), LoopError> {
        match step {
            Step::Start(events) => {
                if events.contains(&WakeEvent::Room) {
                    self.active_turn = self.queued_turn.take();
                }
                let runner = Arc::clone(&self.runner);
                let room = self.room.clone();
                self.running.0 = Some(tokio::spawn(async move { runner.run_with_room(events, room).await }));
                Ok(())
            }
            Step::Limited { notify: true } => {
                let code = self
                    .host
                    .notify(LIMITED_TITLE, LIMITED_TEXT)
                    .await
                    .map_err(LoopError::Notify)?;
                (code == ExitCode::SUCCESS)
                    .then_some(())
                    .ok_or(LoopError::NoticeRefused)
            }
            Step::Limited { notify: false } | Step::Wait => Ok(()),
        }
    }
    /// Awaits the active model run handle; pends when idle. Cancel-safe: no state changes after `.await`.
    async fn await_run(&mut self) -> Result<Result<(), RunFailure>, task::JoinError> {
        match self.running.0.as_mut() {
            Some(handle) => handle.await,
            None => std::future::pending().await,
        }
    }
    /// Clears the finished run, propagates any error, and dispatches queued events.
    async fn complete_run(&mut self, result: Result<Result<(), RunFailure>, task::JoinError>) -> Result<(), LoopError> {
        self.running.0 = None;
        self.active_turn = None;
        result.map_err(LoopError::RunJoin)?.map_err(LoopError::Run)?;
        let step = self.supervision.finish(self.clock.elapsed());
        self.dispatch(step).await
    }
}
/// Follows one daemon subscription on `socket` until closed, without reconnects or timers.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "tests drive one connection; command runs supervise")
)]
pub(crate) async fn wake_loop<R: ModelRun>(
    socket: &Path,
    token: ControlToken,
    limits: Limits,
    runner: Arc<R>,
) -> Result<(), LoopError> {
    let mut link = SupervisorLink::open(socket, token).await.map_err(LoopError::Link)?;
    let mut wakeups = Wakeups::new(limits, runner, Arc::new(Quiet));
    loop {
        tokio::select! {
            done = wakeups.await_run() => wakeups.complete_run(done).await?,
            next = link.next_event() => match next.map_err(LoopError::Link)? {
                Some(event) => if let Some(wake) = wake_of(&event.event) { wakeups.offer(wake).await?; },
                None => break,
            },
        }
    }
    while let Some(handle) = wakeups.running.0.take() {
        wakeups.complete_run(handle.await).await?;
    }
    Ok(())
}
/// Events delivered by the daemon reader to the existing wake queue.
enum FeedItem {
    /// A subscribed daemon event or an outage observation.
    Wake(WakeEvent),
    /// A queued room assignment discovered by authenticated polling.
    Room(agent_core::state::RoomId),
}
/// Records an unanswered check and sends [`WakeEvent::DaemonSilent`] once after [`SILENT_AFTER`]; `false` if closed.
async fn record_outage(since: &mut Option<Instant>, notified: &mut bool, events: &mpsc::Sender<FeedItem>) -> bool {
    let start = *since.get_or_insert_with(Instant::now);
    if !*notified && start.elapsed() >= SILENT_AFTER {
        if events.send(FeedItem::Wake(WakeEvent::DaemonSilent)).await.is_err() {
            return false;
        }
        *notified = true;
    }
    true
}
/// The token in the token file of `dir`, which the daemon rewrites at every start; `last` when there is no directory,
/// or when the file cannot be read (logged), so that a passing read failure does not drop a token that may still work.
async fn current_token(dir: Option<&Path>, last: &ControlToken) -> ControlToken {
    let Some(dir) = dir else {
        return last.clone();
    };
    match super::socket::read_token(dir).await {
        Ok(token) => token,
        Err(error) => {
            tracing::warn!(error = %error, "cannot read the supervisor's token again; the last one is kept");
            last.clone()
        }
    }
}
/// Keeps a subscription to the daemon open, polling the room every [`POLL_EVERY`], probing its status every
/// [`PROBE_EVERY`] and reporting [`SILENT_AFTER`] once per outage.
/// Each new connection presents the token of `token_dir` as it is then (#1291).
async fn feed(socket: PathBuf, mut token: ControlToken, token_dir: Option<PathBuf>, events: mpsc::Sender<FeedItem>) {
    let (mut since, mut notified) = (None, false);
    loop {
        token = current_token(token_dir.as_deref(), &token).await;
        match SupervisorLink::open(&socket, token.clone()).await {
            Ok(mut link) => {
                (since, notified) = (None, false);
                let mut room_poll = tokio::time::interval_at(Instant::now() + POLL_EVERY, POLL_EVERY);
                let mut probe = tokio::time::interval_at(Instant::now() + PROBE_EVERY, PROBE_EVERY);
                loop {
                    tokio::select! {
                        next = link.next_event() => match next {
                            Ok(Some(event)) => {
                                (since, notified) = (None, false);
                                if let Some(wake) = wake_of(&event.event) && events.send(FeedItem::Wake(wake)).await.is_err() { return; }
                            }
                            Ok(None) => break,
                            Err(error) => { tracing::warn!(error = %error, "the daemon closed the supervisor's subscription with an error"); break; }
                        },
                        _ = room_poll.tick() => {
                            let room = RoomTurnSession { socket: socket.clone(), token: token.clone() };
                            match room.assignment(super::socket::RoomPollMode::Summary).await {
                                Ok(found) => {
                                    (since, notified) = (None, false);
                                    if let Some(part) = found && events.send(FeedItem::Room(part.first)).await.is_err() { return; }
                                }
                                // No answer at all: the daemon is silent, as for a failed probe.
                                Err(error @ (LinkError::Timeout | LinkError::Connect(..))) => {
                                    tracing::warn!(error = %error, "the daemon does not answer the room poll");
                                    if !record_outage(&mut since, &mut notified, &events).await { return; }
                                }
                                // The daemon answered (a refusal, a closed connection): it is alive.
                                Err(error) => tracing::warn!(error = %error, "cannot poll the supervisor room"),
                            }
                        },
                        _ = probe.tick() => match SupervisorLink::probe(&socket, token.clone()).await {
                            Ok(()) => (since, notified) = (None, false),
                            Err(error) => {
                                tracing::warn!(error = %error, "the supervisor's liveness probe failed");
                                if !record_outage(&mut since, &mut notified, &events).await { return; }
                            }
                        },
                    }
                }
            }
            Err(error) => tracing::warn!(error = %error, "the daemon's events are not followed; retrying"),
        }
        if !record_outage(&mut since, &mut notified, &events).await {
            return;
        }
        tokio::time::sleep(POLL_EVERY).await;
    }
}
/// The notification files seen so far in the notifications directory: each new one wakes the supervisor.
pub(crate) struct NoticeWatch {
    /// The directory the notification files are in.
    dir: PathBuf,
    /// The file names read by the last scan.
    seen: BTreeSet<OsString>,
}
impl NoticeWatch {
    /// Watches `dir` from now on: files already present do not wake the supervisor.
    pub(crate) async fn start(dir: PathBuf) -> Result<Self, LoopError> {
        let seen = scan(&dir).await?;
        Ok(Self { dir, seen })
    }
    /// The number of files that appeared since the last scan.
    pub(crate) async fn new_files(&mut self) -> Result<usize, LoopError> {
        let now = scan(&self.dir).await?;
        let new = now.difference(&self.seen).count();
        self.seen = now;
        Ok(new)
    }
}
/// The names of the files in `dir`; a directory that does not exist yet has none.
async fn scan(dir: &Path) -> Result<BTreeSet<OsString>, LoopError> {
    let mut names = BTreeSet::new();
    let err = |source| LoopError::Notifications(dir.to_path_buf(), source);
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(names),
        Err(source) => return Err(err(source)),
    };
    while let Some(entry) = entries.next_entry().await.map_err(err)? {
        names.insert(entry.file_name());
    }
    Ok(names)
}
/// Where the supervisor's loop reads from and reports to.
pub(crate) struct Sources {
    /// The daemon's supervisor socket.
    pub(crate) socket: PathBuf,
    /// The token that the subscription presents.
    pub(crate) token: ControlToken,
    /// The directory of the supervisor's token file, read again before each new connection because the daemon issues a
    /// new token at every start (#1291); `None` keeps `token` for good.
    pub(crate) token_dir: Option<PathBuf>,
    /// The directory of the notification files.
    pub(crate) notifications: PathBuf,
}
/// Polls `Status`/`Show` over `supervisor.sock` and returns how many newly stalled non-harness rounds were found.
pub(super) async fn poll_stalls(
    socket: &Path,
    token: &ControlToken,
    stall_after: Duration,
    reported: &mut BTreeSet<(RoundId, Timestamp)>,
    now: time::UtcDateTime,
) -> usize {
    let Ok(waits) = SupervisorLink::open_round_waits(socket, token.clone())
        .await
        .inspect_err(|error| tracing::warn!(error = %error, "cannot poll open rounds for stalls"))
    else {
        return 0;
    };
    let active: BTreeSet<_> = waits
        .into_iter()
        .filter_map(|(round, line)| {
            let (owner, since) = parse_wait_line(&line)?;
            let idle = Duration::try_from(now - since.as_utc()).unwrap_or_default();
            stall(idle, owner, stall_after).map(|_| (round, since))
        })
        .collect();
    let fresh = active.difference(reported).count();
    *reported = active;
    fresh
}
/// Runs the supervisor until an error: daemon events, notifications, the hourly tick and a held-back queue wake it.
#[cfg_attr(not(test), expect(dead_code, reason = "used in tests"))]
pub(crate) async fn supervise<R: ModelRun, N: Notify>(
    sources: Sources,
    limits: Limits,
    runner: Arc<R>,
    notifier: Arc<N>,
) -> Result<(), LoopError> {
    supervise_with_stall(sources, limits, None, runner, notifier).await
}
/// Runs the supervisor with optional `stall_after` polling of open rounds over `supervisor.sock`.
pub(crate) async fn supervise_with_stall<R: ModelRun, N: Notify>(
    sources: Sources,
    limits: Limits,
    stall_after: Option<Duration>,
    runner: Arc<R>,
    notifier: Arc<N>,
) -> Result<(), LoopError> {
    supervise_loop(
        sources,
        limits,
        stall_after,
        runner,
        Arc::new(NotifyOnly(notifier)),
        Revive::Denied,
    )
    .await
}
/// Runs the supervisor with a host helper that can restart a silent daemon when `revive` allows it.
pub(crate) async fn supervise_with_host<R: ModelRun, H: Host>(
    sources: Sources,
    limits: Limits,
    stall_after: Option<Duration>,
    runner: Arc<R>,
    host: Arc<H>,
    revive: Revive,
) -> Result<(), LoopError> {
    supervise_loop(sources, limits, stall_after, runner, host, revive).await
}
/// Whether the daemon is silent, asking the host helper again with a bounded delay while it is busy.
async fn daemon_is_silent<H: Host>(host: &H) -> bool {
    loop {
        match host.status().await {
            Ok(ExitCode::SUCCESS) => return false,
            Ok(code) if code == ExitCode::from(EXIT_REFUSED) => {}
            Ok(_) => {
                tracing::warn!("the host helper reports that the daemon does not answer");
                return true;
            }
            Err(error) => {
                tracing::warn!(error = %error, "cannot ask the host helper for the daemon's status");
            }
        }
        tokio::time::sleep(STATUS_BUSY_RETRY).await;
    }
}
/// Files the outage notice with the human, retrying with bounded backoff while the host helper refuses or cannot run.
async fn deliver_notice<H: Host>(host: &H, title: &str, text: &str) {
    let mut delay = NOTICE_RETRY_FIRST;
    for attempt in 1usize.. {
        let retry = match host.notify(title, text).await {
            Ok(ExitCode::SUCCESS) => return,
            Ok(code) if code == ExitCode::from(EXIT_REFUSED) => true,
            Ok(_) => false,
            Err(error) => {
                tracing::warn!(error = %error, "cannot notify the human about the silent daemon; retrying");
                true
            }
        };
        if !retry {
            tracing::warn!(
                attempt,
                "the host helper did not file the notice about the silent daemon"
            );
            return;
        }
        tracing::warn!(
            attempt,
            "the host helper did not file the notice about the silent daemon; retrying"
        );
        tokio::time::sleep(delay).await;
        delay = delay.saturating_mul(2).min(NOTICE_RETRY_MAX);
    }
}
/// Waits out the grace for the systemd restart and, if the daemon still does not answer, revives it when allowed
/// and tells the human.
async fn watch_dead_daemon<H: Host>(host: Arc<H>, revive: Revive) {
    if !daemon_is_silent(&*host).await {
        return;
    }
    tokio::time::sleep(REVIVE_GRACE).await;
    if !daemon_is_silent(&*host).await {
        return;
    }
    let text = match revive {
        Revive::Allowed => match host.restart().await {
            Ok(ExitCode::SUCCESS) => REVIVED_TEXT,
            Ok(_) => {
                tracing::warn!("the host helper did not carry out the restart of the silent daemon");
                REVIVE_FAILED_TEXT
            }
            Err(error) => {
                tracing::warn!(error = %error, "cannot ask the host helper to restart the silent daemon");
                REVIVE_FAILED_TEXT
            }
        },
        Revive::Denied => NOT_REVIVED_TEXT,
    };
    let title = host.supervisor_name().map_or_else(
        || "supervisor daemon silent".to_owned(),
        |name| format!("supervisor {name}: daemon silent"),
    );
    deliver_notice(&*host, &title, text).await;
}
/// Starts the watch of a silent daemon, replacing any previous watch task.
async fn start_dead_watch<H: Host>(slot: &mut Option<AbortOnDrop<()>>, host: Arc<H>, revive: Revive) {
    if let Some(mut previous) = slot.take() {
        previous
            .abort_and_join("the daemon watch task failed while replacing it")
            .await;
    }
    *slot = Some(AbortOnDrop(Some(tokio::spawn(async move {
        watch_dead_daemon(host, revive).await;
    }))));
}
/// The loop of [`supervise_with_host`] and [`supervise_with_stall`]: follows the events and runs the model.
async fn supervise_loop<R: ModelRun, H: Host>(
    sources: Sources,
    limits: Limits,
    stall_after: Option<Duration>,
    runner: Arc<R>,
    host: Arc<H>,
    revive: Revive,
) -> Result<(), LoopError> {
    let (stall_socket, mut stall_token) = (sources.socket.clone(), sources.token.clone());
    let token_dir = sources.token_dir.clone();
    let mut reported_stalls = BTreeSet::new();
    let (sender, mut receiver) = mpsc::channel(FEED_CAPACITY);
    let mut reader = AbortOnDrop(Some(tokio::spawn(feed(
        sources.socket,
        sources.token,
        sources.token_dir,
        sender,
    ))));
    let mut dead_watch: Option<AbortOnDrop<()>> = None;
    let watch_host = Arc::clone(&host);
    let mut wakeups = Wakeups::new(limits, runner, host);
    wakeups.room = Some(RoomTurnSession {
        socket: stall_socket.clone(),
        token: stall_token.clone(),
    });
    let outcome = async {
        let mut notices = NoticeWatch::start(sources.notifications).await?;
        let mut poll = tokio::time::interval(POLL_EVERY);
        let mut notice_scan = tokio::time::interval(NOTICE_SCAN_EVERY);
        let mut stall_poll = tokio::time::interval_at(Instant::now() + STALL_POLL_EVERY, STALL_POLL_EVERY);
        let mut tick = tokio::time::interval_at(Instant::now() + TICK_EVERY, TICK_EVERY);
        loop {
            tokio::select! {
                done = wakeups.await_run() => wakeups.complete_run(done).await?,
                item = receiver.recv() => match item {
                    Some(FeedItem::Wake(wake)) => {
                        if wake == WakeEvent::DaemonSilent {
                            start_dead_watch(&mut dead_watch, Arc::clone(&watch_host), revive).await;
                        }
                        wakeups.offer(wake).await?;
                    }
                    Some(FeedItem::Room(first)) => wakeups.offer_turn(first).await?,
                    None => break,
                },
                _ = tick.tick() => wakeups.offer(WakeEvent::Tick).await?,
                _ = poll.tick() => {
                    // The stall polls and the room turns present the token the daemon issued last (#1291).
                    stall_token = current_token(token_dir.as_deref(), &stall_token).await;
                    wakeups.room = Some(RoomTurnSession { socket: stall_socket.clone(), token: stall_token.clone() });
                    let step = wakeups.supervision.poll(wakeups.clock.elapsed());
                    wakeups.dispatch(step).await?;
                },
                _ = notice_scan.tick() => {
                    for _ in 0..notices.new_files().await? { wakeups.offer(WakeEvent::Notice).await?; }
                }
                _ = stall_poll.tick() => {
                    if let Some(after) = stall_after {
                        let count = poll_stalls(&stall_socket, &stall_token, after, &mut reported_stalls, time::UtcDateTime::now()).await;
                        for _ in 0..count { wakeups.offer(WakeEvent::Stall).await?; }
                    }
                }
            }
        }
        Ok(())
    }
    .await;
    wakeups
        .running
        .abort_and_join("the model run task failed during shutdown")
        .await;
    if outcome.is_err() {
        reader
            .abort_and_join("the daemon reader task failed during shutdown")
            .await;
    } else if let Some(handle) = reader.0.take() {
        join_reader(handle).await?;
    }
    if let Some(mut watch) = dead_watch.take()
        && let Some(handle) = watch.0.as_mut()
    {
        match tokio::time::timeout(SHUTDOWN_WATCH_TIMEOUT, handle).await {
            Ok(Err(err)) if !err.is_cancelled() => {
                tracing::warn!(error = %err, "the daemon watch task failed during shutdown");
            }
            Ok(_) => {}
            Err(_) => {
                tracing::warn!("the daemon watch task did not finish during shutdown; aborting it");
                watch.abort_and_join("the daemon watch task failed after abort").await;
            }
        }
    }
    outcome
}
/// Observes a finished reader task, returning [`LoopError::ReaderJoin`] if it panicked.
pub(super) async fn join_reader(reader: task::JoinHandle<()>) -> Result<(), LoopError> {
    reader.await.map_err(LoopError::ReaderJoin)
}

#[cfg(test)]
mod host_credentials_tests;
#[cfg(test)]
mod turn_tests;

#[cfg(test)]
mod proposal_tests;
