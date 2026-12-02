//! The live updates of the dashboard: one watch of `state.json` for the whole process, and the `/events` stream that
//! every open page listens to. The stream sends `state` when the state file changes, `tick` every [`TICK`] so that
//! the live blocks reload even when no change is seen, and a comment every [`KEEP_ALIVE`] so that idle connections
//! stay open.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agent_runtime::process::error_chain;
use agent_runtime::store::Home;
use axum::body::Body;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use notify::Watcher;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{broadcast, watch};
use tokio::task::{JoinError, JoinSet};
use tokio::time::Instant;
use tokio_util::io::ReaderStream;

/// Seconds between two `tick` events: the longest a live block waits for a reload when no change is seen.
pub(crate) const TICK: Duration = Duration::from_secs(2);

/// Seconds between two keep-alive comments, so that an idle connection is not closed by a proxy.
pub(crate) const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// How often a stream sends its ticks and its keep-alive comments; the tests use shorter intervals than the server.
#[derive(Debug, Clone, Copy)]
struct Pace {
    /// Time between two `tick` events.
    tick: Duration,
    /// Time between two keep-alive comments.
    keep_alive: Duration,
}

/// The pace of every stream the server opens.
const PACE: Pace = Pace {
    tick: TICK,
    keep_alive: KEEP_ALIVE,
};

/// How many state changes a stream may fall behind before it is told one `state` and goes on: a lagged stream only
/// needs to reload the lists once, not to see every change.
const CHANNEL_CAPACITY: usize = 16;

/// How many bytes of frames may wait in the pipe between the feed task and the response before the task waits for
/// the client to read them. Frames are a few bytes each, so this only bounds a client that stops reading.
const PIPE_CAPACITY: usize = 4096;

/// The frame of a state change: the page reloads the lists of the state.
const STATE_FRAME: &[u8] = b"event: state\ndata: 1\n\n";

/// The frame of a tick: the page reloads the logs, the host and the actions.
const TICK_FRAME: &[u8] = b"event: tick\ndata: 1\n\n";

/// The frame that keeps an idle connection open; a comment, so no page reacts to it.
const KEEP_ALIVE_FRAME: &[u8] = b": keep-alive\n\n";

/// Why the watch of `state.json` could not be started.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WatchError {
    /// The system's watcher could not be created.
    #[error("cannot start the file watcher")]
    Start(#[source] notify::Error),
    /// The state file's path has no file name, so there is nothing to match the events against.
    #[error("the state file has no file name")]
    NoFileName,
    /// The directory of the state file could not be watched.
    #[error("cannot watch {path:?}")]
    Watch {
        /// The directory that was to be watched.
        path: PathBuf,
        /// The system's reason.
        #[source]
        source: notify::Error,
    },
}

/// The process's watch of the state file and the channel its streams subscribe to.
pub(crate) struct Hub {
    /// Carries one message per change of the state file; each stream holds a receiver of its own.
    changes: broadcast::Sender<()>,
    /// Set to `true` when the server stops: every stream then ends. A stream reads it through its own receiver.
    stop: watch::Sender<bool>,
    /// The tasks that feed the open streams. Finished ones are collected when a stream opens and, after the stop,
    /// all of them by [`Hub::join_feeds`], so that a panic of a task is seen and reported, never lost.
    feeds: Mutex<JoinSet<()>>,
    /// The system's watcher. It must live as long as the hub: dropping it stops the watch. `None` when it could not
    /// be started; the streams then send only the ticks.
    _watcher: Option<notify::RecommendedWatcher>,
}

impl Hub {
    /// Watches the state file of `home` and starts the channel of its streams.
    ///
    /// A watcher that cannot start is reported once, as a warning; the dashboard still serves its pages and the
    /// streams still send their ticks.
    pub(crate) fn start(home: &Home) -> Self {
        let (changes, _) = broadcast::channel(CHANNEL_CAPACITY);
        let watcher = match watch(&home.state_file(), changes.clone()) {
            Ok(watcher) => Some(watcher),
            Err(error) => {
                tracing::warn!(error = %error_chain(&error), "state.json changes are not seen; the dashboard refreshes on its ticks only");
                None
            }
        };
        Self {
            changes,
            stop: watch::channel(false).0,
            feeds: Mutex::new(JoinSet::new()),
            _watcher: watcher,
        }
    }
}

impl Hub {
    /// Ends the open event streams: each one finishes its body at its next frame, and a stream opened later ends at
    /// once. Called when the server stops, so that the graceful shutdown does not wait for the browsers.
    pub(crate) fn stop(&self) {
        // The return value is the previous flag, which nobody needs: a second stop changes nothing.
        self.stop.send_replace(true);
    }

    /// Waits for the tasks of the open streams to end and reports each one that failed. Call it after [`Hub::stop`],
    /// or it waits for as long as the clients stay connected.
    pub(crate) async fn join_feeds(&self) {
        let mut feeds = std::mem::take(&mut *self.feeds());
        while let Some(finished) = feeds.join_next().await {
            observe(finished);
        }
    }

    /// The set of feed tasks. A panic of a task cannot poison it (the lock is held only to spawn or collect), and the
    /// set stays consistent whatever happened to another holder, so a poisoned lock is taken as it is.
    fn feeds(&self) -> MutexGuard<'_, JoinSet<()>> {
        self.feeds.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Reports the end of a feed task that did not finish normally.
fn observe(finished: Result<(), JoinError>) {
    if let Err(error) = finished {
        tracing::error!(%error, "an event stream task failed");
    }
}

/// Watches the directory of `state_path` and sends a change on `changes` for each write of the state file.
fn watch(state_path: &Path, changes: broadcast::Sender<()>) -> Result<notify::RecommendedWatcher, WatchError> {
    let state_name = state_path
        .file_name()
        .map(OsString::from)
        .ok_or(WatchError::NoFileName)?;
    let directory = state_path.parent().ok_or(WatchError::NoFileName)?.to_path_buf();
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| match result {
        Ok(event) if mentions(&event, &state_name) => send(&changes),
        Ok(_) => {}
        // The system lost track of the directory: a change may have been missed, so the pages reload their lists.
        Err(error) => {
            tracing::warn!(%error, "the watch of the state file reported an error; the pages reload their lists");
            send(&changes);
        }
    })
    .map_err(WatchError::Start)?;
    watcher
        .watch(&directory, notify::RecursiveMode::NonRecursive)
        .map_err(|source| WatchError::Watch {
            path: directory,
            source,
        })?;
    Ok(watcher)
}

/// Whether `event` is a change of the file named `name` (reads do not change the state).
fn mentions(event: &notify::Event, name: &OsString) -> bool {
    !matches!(event.kind, notify::EventKind::Access(_))
        && event
            .paths
            .iter()
            .any(|path| path.file_name() == Some(name.as_os_str()))
}

/// Tells the open streams of a change.
fn send(changes: &broadcast::Sender<()>) {
    // An error here means no stream is subscribed: nobody is left to tell, which is the intended outcome.
    if changes.send(()).is_err() {
        tracing::trace!("state change not sent: no event stream is open");
    }
}

#[cfg(test)]
mod tests;

/// The answer of `GET /events`: a `text/event-stream` body fed by a task of the hub, which ends when the client goes
/// or the hub stops.
pub(crate) fn events_response(hub: &Hub) -> Response {
    let (writer, reader) = tokio::io::duplex(PIPE_CAPACITY);
    {
        let mut feeds = hub.feeds();
        // Streams that ended since the last request are collected here, so the set does not grow with every reconnect.
        while let Some(finished) = feeds.try_join_next() {
            observe(finished);
        }
        feeds.spawn(feed(hub.changes.subscribe(), hub.stop.subscribe(), writer, PACE));
    }
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(ReaderStream::new(reader)),
    )
        .into_response()
}

/// Writes the frames of one stream into `writer` until the client is gone or `stop` is set.
///
/// A lagged subscription is answered with one `state` frame, since the page reloads its lists anyway. The task ends
/// when a write fails (the response was dropped, so the client has disconnected) and when the hub stops, also while a
/// write waits for a client that does not read.
async fn feed<W: AsyncWrite + Unpin>(
    mut changes: broadcast::Receiver<()>,
    mut stop: watch::Receiver<bool>,
    mut writer: W,
    pace: Pace,
) {
    let mut tick = tokio::time::interval_at(Instant::now() + pace.tick, pace.tick);
    let mut keep_alive = tokio::time::interval_at(Instant::now() + pace.keep_alive, pace.keep_alive);
    loop {
        // `wait_for` answers at once when the flag is already set, so a stream opened after the stop ends without a
        // frame; it also ends when the hub is dropped, since no stop can come then.
        let frame = tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => return,
            change = changes.recv() => match change {
                Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) => STATE_FRAME,
                // The hub is gone: the process is shutting down and no change will come.
                Err(broadcast::error::RecvError::Closed) => return,
            },
            _ = tick.tick() => TICK_FRAME,
            _ = keep_alive.tick() => KEEP_ALIVE_FRAME,
        };
        let written = tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => return,
            written = writer.write_all(frame) => written,
        };
        if let Err(error) = written {
            tracing::debug!(%error, "event stream ended: the client is gone");
            return;
        }
    }
}
