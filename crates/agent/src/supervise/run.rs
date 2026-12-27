//! The loop of `agent supervise`: it reads the daemon's events, watches the notifications and the clock, asks
//! `agent_core::supervise` whether each one starts a model run, and runs the model through a [`ModelRun`] while the
//! events of the run keep arriving. A run in progress is waited for; the events that arrive meanwhile wait in the
//! subscription and in the queue of `agent_core::supervise`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use agent_core::protocol::{ControlToken, Event, EventKind};
use agent_core::state::RoundEnd;
use agent_core::supervise::{Limits, Step, Supervision, WakeEvent};
use tokio::sync::mpsc;

use super::socket::{LinkError, SupervisorLink};
use crate::commands::hostctl::HostctlError;

/// How often the loop looks at what has no event of its own: new notifications and a queue held back by the limit.
/// The daemon is reconnected at the same period.
const POLL_EVERY: Duration = Duration::from_secs(30);

/// The period of the hourly tick that wakes the supervisor even when nothing else happened.
const TICK_EVERY: Duration = Duration::from_mins(60);

/// How long the daemon may stay unreachable before the supervisor is woken about it (once per outage).
const SILENT_AFTER: Duration = Duration::from_mins(2);

/// How many events may wait between the reader of the subscription and the loop before the reader waits.
const FEED_CAPACITY: usize = 64;

/// The title of the one notice the human gets when the hourly limit holds the queue back.
const LIMITED_TITLE: &str = "supervisor limited";

/// Why the loop ended with an error.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LoopError {
    /// The loop could not connect to the daemon or subscribe to its events.
    #[error("the supervisor cannot follow the daemon's events")]
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "only wake_loop reports it, and the tests drive that loop")
    )]
    Link(#[source] LinkError),
    /// A model run failed; the loop stops so the unit's restart shows the failure.
    #[error("the supervisor's model run failed")]
    Run(#[source] RunFailure),
    /// The notifications directory could not be read.
    #[error("cannot read the notifications directory {path:?}")]
    Notifications {
        /// The directory that was read.
        path: PathBuf,
        /// The OS failure.
        #[source]
        source: io::Error,
    },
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
    /// The model run is not built yet: this command only wakes the supervisor and records the events.
    #[error("the supervisor's model run is not implemented yet: it comes with item 1.2")]
    NotImplemented,
}

/// One model run of a supervisor, started with the events that woke it.
pub(crate) trait ModelRun: Send + Sync + 'static {
    /// Runs the model once with `events`, and returns when the run ends.
    ///
    /// # Errors
    /// [`RunFailure`] when the run cannot be started or ends with an error.
    fn run(&self, events: Vec<WakeEvent>) -> impl Future<Output = Result<(), RunFailure>> + Send;
}

/// The model run of this item: it refuses every start, so the loop stops at the first wake-up.
pub(crate) struct NotImplementedRun;

impl ModelRun for NotImplementedRun {
    fn run(&self, _events: Vec<WakeEvent>) -> impl Future<Output = Result<(), RunFailure>> + Send {
        std::future::ready(Err(RunFailure::NotImplemented))
    }
}

/// Tells the human, through the host side of the supervisor, that the hourly limit holds the queue back.
pub(crate) trait Notify: Send + Sync + 'static {
    /// Sends `title` and `text` to the human and returns the exit status the service gives the notice: success when
    /// it is filed.
    ///
    /// # Errors
    /// [`HostctlError`] when the notice cannot be sent or no answer comes.
    fn notify(&self, title: &str, text: &str) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send;
}

/// The notifier of a loop that tells nobody: [`wake_loop`] follows events without the notices of the command.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "only wake_loop uses it, and the tests drive that loop")
)]
pub(crate) struct Quiet;

impl Notify for Quiet {
    fn notify(&self, _title: &str, _text: &str) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send {
        std::future::ready(Ok(ExitCode::SUCCESS))
    }
}

/// The notifier of the command: `agent hostctl notify` through the host socket.
pub(crate) struct HostNotifier {
    /// The host socket the notice is sent to.
    pub(crate) socket: PathBuf,
}

impl Notify for HostNotifier {
    async fn notify(&self, title: &str, text: &str) -> Result<ExitCode, HostctlError> {
        let mut answer = Vec::new();
        crate::commands::hostctl::notify::send(
            &self.socket,
            title,
            text,
            &mut answer,
            crate::commands::hostctl::notify::ANSWER_TIMEOUT,
        )
        .await
    }
}

/// The wake-up of a daemon event, or `None` when the event wakes no supervisor.
#[must_use]
pub(crate) fn wake_of(kind: &EventKind) -> Option<WakeEvent> {
    match kind {
        EventKind::QuestionAsked { .. } => Some(WakeEvent::Question),
        EventKind::RoundClosed {
            how: RoundEnd::Merged, ..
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

/// The supervision state of one supervisor and the model runs it starts.
pub(crate) struct Wakeups<R: ModelRun, N: Notify> {
    /// The queue, the limits and the runs of the last hour.
    supervision: Supervision,
    /// The model run that each start calls.
    runner: Arc<R>,
    /// Tells the human once when the hourly limit holds the queue back.
    notifier: Arc<N>,
    /// The origin of the times `supervision` is given.
    clock: Instant,
}

/// The text of the one notice the human gets when the hourly limit holds the queue back.
const LIMITED_TEXT: &str = "The supervisor has used its runs for this hour; its events wait for the next one.";

impl<R: ModelRun, N: Notify> Wakeups<R, N> {
    /// A supervisor with `limits`, starting its runs with `runner` and telling the human through `notifier`.
    fn new(limits: Limits, runner: Arc<R>, notifier: Arc<N>) -> Self {
        Self {
            supervision: Supervision::new(limits),
            runner,
            notifier,
            clock: Instant::now(),
        }
    }

    /// Records a wake-up and runs every model run it starts.
    async fn offer(&mut self, wake: WakeEvent) -> Result<(), LoopError> {
        let step = self.supervision.offer(self.clock.elapsed(), wake);
        self.run_started(step).await
    }

    /// Lets a held-back queue start when the hourly limit allows it.
    async fn poll(&mut self) -> Result<(), LoopError> {
        let step = self.supervision.poll(self.clock.elapsed());
        self.run_started(step).await
    }

    /// Runs the model for each start in `step`, one after the other, until a step no longer starts a run.
    async fn run_started(&mut self, mut step: Step) -> Result<(), LoopError> {
        loop {
            match step {
                Step::Start(events) => {
                    self.runner.run(events).await.map_err(LoopError::Run)?;
                    step = self.supervision.finish(self.clock.elapsed());
                }
                Step::Limited { notify: true } => return self.tell_human_limited().await,
                Step::Limited { notify: false } | Step::Wait => return Ok(()),
            }
        }
    }

    /// Sends the one notice of an hour in which the limit holds the queue back.
    async fn tell_human_limited(&self) -> Result<(), LoopError> {
        let code = self
            .notifier
            .notify(LIMITED_TITLE, LIMITED_TEXT)
            .await
            .map_err(LoopError::Notify)?;
        if code != ExitCode::SUCCESS {
            return Err(LoopError::NoticeRefused);
        }
        Ok(())
    }
}

/// Follows the daemon's events from `socket` and runs the model for each wake-up within `limits`, until the daemon
/// closes the connection; a run in progress is waited for. Unlike [`supervise`] it reconnects nothing, has no timers
/// and tells the human nothing about the limit.
///
/// # Errors
/// [`LoopError::Link`] when the daemon cannot be connected to or does not accept the subscription,
/// [`LoopError::Run`] when a model run fails.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the tests drive the loop through one connection; the command runs supervise"
    )
)]
pub(crate) async fn wake_loop<R: ModelRun>(
    socket: &Path,
    token: ControlToken,
    limits: Limits,
    runner: Arc<R>,
) -> Result<(), LoopError> {
    let mut link = SupervisorLink::connect(socket, token).await.map_err(LoopError::Link)?;
    link.subscribe().await.map_err(LoopError::Link)?;
    let mut wakeups = Wakeups::new(limits, runner, Arc::new(Quiet));
    while let Some(event) = link.next_event().await.map_err(LoopError::Link)? {
        if let Some(wake) = wake_of(&event.event) {
            wakeups.offer(wake).await?;
        }
    }
    Ok(())
}

/// What the reader of the daemon's subscription hands to the loop.
enum Feed {
    /// An event of the subscription.
    Event(Box<Event>),
    /// The daemon has not been reachable for [`SILENT_AFTER`]: sent once per outage.
    Silent,
}

/// Keeps a subscription to the daemon open for the loop: a closed or failed connection is reopened every
/// [`POLL_EVERY`], and an outage of [`SILENT_AFTER`] is reported once. Returns when the loop has dropped its receiver.
async fn feed(socket: PathBuf, token: ControlToken, events: mpsc::Sender<Feed>) {
    let mut down_since: Option<Instant> = None;
    let mut silent_sent = false;
    loop {
        match open_link(&socket, &token).await {
            Ok(link) => {
                down_since = None;
                silent_sent = false;
                if !forward(link, &events).await {
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(error = %error, "the daemon's events are not followed; retrying");
            }
        }
        // The connection is down from here on: an outage starts when a link ends, however it ended.
        let since = *down_since.get_or_insert_with(Instant::now);
        if !silent_sent && since.elapsed() >= SILENT_AFTER {
            if events.send(Feed::Silent).await.is_err() {
                return;
            }
            silent_sent = true;
        }
        tokio::time::sleep(POLL_EVERY).await;
    }
}

/// Connects to the daemon and subscribes to its events.
async fn open_link(socket: &Path, token: &ControlToken) -> Result<SupervisorLink, LinkError> {
    let mut link = SupervisorLink::connect(socket, token.clone()).await?;
    link.subscribe().await?;
    Ok(link)
}

/// Hands the events of `link` to the loop until the daemon closes the connection or the link fails. Returns `false`
/// when the loop has dropped its receiver, `true` when the link has ended.
async fn forward(mut link: SupervisorLink, events: &mpsc::Sender<Feed>) -> bool {
    loop {
        match link.next_event().await {
            Ok(Some(event)) => {
                if events.send(Feed::Event(Box::new(event))).await.is_err() {
                    return false;
                }
            }
            Ok(None) => return true,
            Err(error) => {
                tracing::warn!(error = %error, "the daemon closed the supervisor's subscription with an error");
                return true;
            }
        }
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
    /// Watches `dir` from now on: the files that are there already do not wake the supervisor.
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
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(names),
        Err(source) => {
            return Err(LoopError::Notifications {
                path: dir.to_path_buf(),
                source,
            });
        }
    };
    loop {
        match entries.next_entry().await {
            Ok(Some(entry)) => {
                names.insert(entry.file_name());
            }
            Ok(None) => return Ok(names),
            Err(source) => {
                return Err(LoopError::Notifications {
                    path: dir.to_path_buf(),
                    source,
                });
            }
        }
    }
}

/// Where the supervisor's loop reads from and reports to.
pub(crate) struct Sources {
    /// The daemon's supervisor socket.
    pub(crate) socket: PathBuf,
    /// The token that the subscription presents.
    pub(crate) token: ControlToken,
    /// The directory of the notification files.
    pub(crate) notifications: PathBuf,
}

/// Runs the supervisor until an error: the daemon's events, the notifications, the hourly tick and the held-back queue
/// wake it, and each start runs `runner`. The first time the hourly limit holds the queue back, `notifier` tells the
/// human once.
///
/// # Errors
/// [`LoopError`] for a failed model run, an unreadable notifications directory, a failed notice or a failed reader.
pub(crate) async fn supervise<R: ModelRun, N: Notify>(
    sources: Sources,
    limits: Limits,
    runner: Arc<R>,
    notifier: Arc<N>,
) -> Result<(), LoopError> {
    let (sender, mut receiver) = mpsc::channel(FEED_CAPACITY);
    let reader = tokio::spawn(feed(sources.socket, sources.token, sender));
    let outcome = pump(&mut receiver, sources.notifications, limits, runner, notifier).await;
    reader.abort();
    outcome
}

/// The loop of [`supervise`], reading the events from `receiver` until it fails.
async fn pump<R: ModelRun, N: Notify>(
    receiver: &mut mpsc::Receiver<Feed>,
    notifications: PathBuf,
    limits: Limits,
    runner: Arc<R>,
    notifier: Arc<N>,
) -> Result<(), LoopError> {
    let mut wakeups = Wakeups::new(limits, runner, notifier);
    let mut notices = NoticeWatch::start(notifications).await?;
    let mut poll = tokio::time::interval(POLL_EVERY);
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + TICK_EVERY, TICK_EVERY);
    loop {
        tokio::select! {
            feed = receiver.recv() => match feed {
                Some(Feed::Event(event)) => {
                    if let Some(wake) = wake_of(&event.event) {
                        wakeups.offer(wake).await?;
                    }
                }
                Some(Feed::Silent) => wakeups.offer(WakeEvent::DaemonSilent).await?,
                None => return Ok(()),
            },
            _ = tick.tick() => wakeups.offer(WakeEvent::Tick).await?,
            _ = poll.tick() => {
                for _ in 0..notices.new_files().await? {
                    wakeups.offer(WakeEvent::Notice).await?;
                }
                wakeups.poll().await?;
            }
        }
    }
}
