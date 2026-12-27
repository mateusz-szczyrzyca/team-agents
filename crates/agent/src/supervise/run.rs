//! The loop of `agent supervise`: follows daemon events, notifications and the clock, feeds `agent_core::supervise`,
//! and runs the model through a [`ModelRun`].

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use agent_core::protocol::{ControlToken, EventKind};
use agent_core::state::RoundEnd;
use agent_core::status::ItemStatus;
use agent_core::supervise::{Limits, Step, Supervision, WakeEvent};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::socket::{LinkError, SupervisorLink};
use crate::commands::hostctl::{HostctlError, notify};

/// How often the loop polls new notifications, checks a held-back queue, and retries a closed daemon link.
const POLL_EVERY: Duration = Duration::from_secs(30);
/// The period of the hourly tick that wakes the supervisor even when nothing else happened.
const TICK_EVERY: Duration = Duration::from_mins(60);
/// How long the daemon may stay unreachable before the supervisor is woken about it (once per outage).
const SILENT_AFTER: Duration = Duration::from_mins(2);
/// How many events may wait between the reader of the subscription and the loop before the reader waits.
const FEED_CAPACITY: usize = 64;
/// The title of the one notice the human gets when the hourly limit holds the queue back.
const LIMITED_TITLE: &str = "supervisor limited";
/// The text of the one notice the human gets when the hourly limit holds the queue back.
const LIMITED_TEXT: &str = "The supervisor has used its runs for this hour; its events wait for the next one.";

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
    /// Sends `title` and `text` to the human; success means the notice was filed.
    ///
    /// # Errors
    /// [`HostctlError`] when the notice cannot be sent or no answer comes.
    fn notify(&self, title: &str, text: &str) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send;
}

/// A silent notifier used by [`wake_loop`] in tests.
#[cfg_attr(not(test), expect(dead_code, reason = "only wake_loop uses it in tests"))]
pub(crate) struct Quiet;

impl Notify for Quiet {
    fn notify(&self, _title: &str, _text: &str) -> impl Future<Output = Result<ExitCode, HostctlError>> + Send {
        std::future::ready(Ok(ExitCode::SUCCESS))
    }
}

/// The notifier of the command: `agent hostctl notify` through the host socket path.
pub(crate) struct HostNotifier(pub(crate) PathBuf);

impl Notify for HostNotifier {
    async fn notify(&self, title: &str, text: &str) -> Result<ExitCode, HostctlError> {
        notify::send(&self.0, title, text, &mut Vec::new(), notify::ANSWER_TIMEOUT).await
    }
}

/// The wake-up of a daemon event, or `None` when the event wakes no supervisor.
#[must_use]
pub(crate) fn wake_of(kind: &EventKind) -> Option<WakeEvent> {
    match kind {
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

/// The supervision state of one supervisor and the model runs it starts.
struct Wakeups<R: ModelRun, N: Notify> {
    /// The queue, the limits and the runs of the last hour.
    supervision: Supervision,
    /// The model run that each start calls.
    runner: Arc<R>,
    /// Tells the human once when the hourly limit holds the queue back.
    notifier: Arc<N>,
    /// The origin of the times `supervision` is given.
    clock: Instant,
}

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
        self.run(step).await
    }

    /// Runs the model for each start in `step` until a step no longer starts a run.
    async fn run(&mut self, mut step: Step) -> Result<(), LoopError> {
        loop {
            match step {
                Step::Start(events) => {
                    self.runner.run(events).await.map_err(LoopError::Run)?;
                    step = self.supervision.finish(self.clock.elapsed());
                }
                Step::Limited { notify: true } => {
                    let sent = self.notifier.notify(LIMITED_TITLE, LIMITED_TEXT).await;
                    let code = sent.map_err(LoopError::Notify)?;
                    return if code == ExitCode::SUCCESS {
                        Ok(())
                    } else {
                        Err(LoopError::NoticeRefused)
                    };
                }
                Step::Limited { notify: false } | Step::Wait => return Ok(()),
            }
        }
    }
}

/// Follows one daemon subscription on `socket` until the daemon closes it, without reconnects or timers.
///
/// # Errors
/// [`LoopError::Link`] on connection or subscription failure, [`LoopError::Run`] when a model run fails.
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
    while let Some(event) = link.next_event().await.map_err(LoopError::Link)? {
        if let Some(wake) = wake_of(&event.event) {
            wakeups.offer(wake).await?;
        }
    }
    Ok(())
}

/// Keeps a subscription to the daemon open, retrying every [`POLL_EVERY`] and reporting [`SILENT_AFTER`] once per outage.
async fn feed(socket: PathBuf, token: ControlToken, events: mpsc::Sender<WakeEvent>) {
    let mut down_since: Option<Instant> = None;
    let mut silent_sent = false;
    loop {
        match SupervisorLink::open(&socket, token.clone()).await {
            Ok(mut link) => {
                down_since = None;
                silent_sent = false;
                loop {
                    match link.next_event().await {
                        Ok(Some(event)) => {
                            if let Some(wake) = wake_of(&event.event)
                                && events.send(wake).await.is_err()
                            {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            tracing::warn!(error = %error, "the daemon closed the supervisor's subscription with an error");
                            break;
                        }
                    }
                }
            }
            Err(error) => tracing::warn!(error = %error, "the daemon's events are not followed; retrying"),
        }
        // The connection is down from here on: an outage starts when a link ends, however it ended.
        let since = *down_since.get_or_insert_with(Instant::now);
        if !silent_sent && since.elapsed() >= SILENT_AFTER {
            if events.send(WakeEvent::DaemonSilent).await.is_err() {
                return;
            }
            silent_sent = true;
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
    /// The directory of the notification files.
    pub(crate) notifications: PathBuf,
}

/// Runs the supervisor until an error: daemon events, notifications, the hourly tick and a held-back queue wake it,
/// and the first refusal of an hour notifies the human once through `notifier`.
///
/// # Errors
/// [`LoopError`] for a failed model run, an unreadable notifications directory or a failed notice.
pub(crate) async fn supervise<R: ModelRun, N: Notify>(
    sources: Sources,
    limits: Limits,
    runner: Arc<R>,
    notifier: Arc<N>,
) -> Result<(), LoopError> {
    let (sender, mut receiver) = mpsc::channel(FEED_CAPACITY);
    let reader = tokio::spawn(feed(sources.socket, sources.token, sender));
    let outcome = async {
        let mut wakeups = Wakeups::new(limits, runner, notifier);
        let mut notices = NoticeWatch::start(sources.notifications).await?;
        let mut poll = tokio::time::interval(POLL_EVERY);
        let mut tick = tokio::time::interval_at(Instant::now() + TICK_EVERY, TICK_EVERY);
        loop {
            tokio::select! {
                item = receiver.recv() => match item {
                    Some(wake) => wakeups.offer(wake).await?,
                    None => return Ok(()),
                },
                _ = tick.tick() => wakeups.offer(WakeEvent::Tick).await?,
                _ = poll.tick() => {
                    for _ in 0..notices.new_files().await? {
                        wakeups.offer(WakeEvent::Notice).await?;
                    }
                    let step = wakeups.supervision.poll(wakeups.clock.elapsed());
                    wakeups.run(step).await?;
                }
            }
        }
    }
    .await;
    reader.abort();
    outcome
}
