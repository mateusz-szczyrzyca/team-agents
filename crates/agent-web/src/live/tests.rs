//! The end of the event streams: a stream ends when the hub stops, and a stream opened after that ends at once.

use std::time::Duration;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use axum::body::to_bytes;

use super::*;

/// How long a stream may take to end before the test calls it stuck.
const ENDS_WITHIN: Duration = Duration::from_secs(5);

/// A home in a temporary directory; the directory is removed when the returned guard is dropped.
fn home() -> (tempfile::TempDir, Home) {
    let directory = tempfile::tempdir().unwrap();
    let root: AbsolutePath = directory.path().to_str().unwrap().parse().unwrap();
    (directory, Home::new(&root))
}

/// The whole body of `response`, which must end within [`ENDS_WITHIN`].
async fn body_of_ended_stream(response: Response) -> Vec<u8> {
    let body = tokio::time::timeout(ENDS_WITHIN, to_bytes(response.into_body(), usize::MAX))
        .await
        .expect("the stream ends after the hub stops")
        .unwrap();
    body.to_vec()
}

#[tokio::test]
async fn an_open_stream_ends_when_the_hub_stops() {
    let (_directory, home) = home();
    let hub = Hub::start(&home);
    let response = events_response(&hub);

    hub.stop();

    assert_eq!(body_of_ended_stream(response).await, Vec::<u8>::new());
}

#[tokio::test]
async fn a_stream_opened_after_the_hub_stopped_ends_at_once() {
    let (_directory, home) = home();
    let hub = Hub::start(&home);
    hub.stop();

    let response = events_response(&hub);

    assert_eq!(body_of_ended_stream(response).await, Vec::<u8>::new());
}

/// A pace in which only the keep-alive is due soon: no tick comes within a test.
const KEEP_ALIVE_ONLY: Pace = Pace {
    tick: Duration::from_secs(3600),
    keep_alive: Duration::from_millis(20),
};

/// A pace in which only the tick is due soon: no keep-alive comes within a test.
const TICK_ONLY: Pace = Pace {
    tick: Duration::from_millis(20),
    keep_alive: Duration::from_secs(3600),
};

/// Reads from `reader` until `needle` has been seen, or fails the test when `ENDS_WITHIN` passes or the stream ends.
async fn read_until(reader: &mut tokio::io::DuplexStream, needle: &str) -> String {
    use tokio::io::AsyncReadExt;
    let mut text = String::new();
    let read = async {
        let mut buffer = [0_u8; 256];
        while !text.contains(needle) {
            let count = reader.read(&mut buffer).await.unwrap();
            assert_ne!(count, 0, "the stream ended before {needle:?}; saw {text:?}");
            text.push_str(&String::from_utf8_lossy(buffer.get(..count).unwrap()));
        }
    };
    tokio::time::timeout(ENDS_WITHIN, read)
        .await
        .unwrap_or_else(|_| panic!("{needle:?} did not come; saw {text:?}"));
    text
}

#[tokio::test]
async fn a_lagged_stream_gets_a_state_frame_and_goes_on_with_its_ticks() {
    let (changes, receiver) = broadcast::channel(1);
    for _ in 0..4 {
        changes.send(()).unwrap();
    }
    let (mut reader, writer) = tokio::io::duplex(PIPE_CAPACITY);
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(feed(receiver, stopped, writer, TICK_ONLY));

    let text = read_until(&mut reader, "event: tick").await;

    assert!(text.starts_with("event: state\ndata: 1\n\n"), "{text:?}");
    stop.send_replace(true);
    tokio::time::timeout(ENDS_WITHIN, task).await.unwrap().unwrap();
}

#[tokio::test]
async fn an_idle_stream_sends_the_keep_alive_comment() {
    let (_changes, receiver) = broadcast::channel(CHANNEL_CAPACITY);
    let (mut reader, writer) = tokio::io::duplex(PIPE_CAPACITY);
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(feed(receiver, stopped, writer, KEEP_ALIVE_ONLY));

    let text = read_until(&mut reader, ": keep-alive\n\n").await;

    assert_eq!(text, ": keep-alive\n\n");
    stop.send_replace(true);
    tokio::time::timeout(ENDS_WITHIN, task).await.unwrap().unwrap();
}

#[tokio::test]
async fn the_stop_ends_a_stream_whose_client_does_not_read() {
    let (_changes, receiver) = broadcast::channel(CHANNEL_CAPACITY);
    // One byte of room and nobody reading: the first frame cannot be written.
    let (_reader, writer) = tokio::io::duplex(1);
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(feed(receiver, stopped, writer, TICK_ONLY));
    tokio::time::sleep(Duration::from_millis(100)).await;

    stop.send_replace(true);

    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("the feed ends although its write is blocked")
        .unwrap();
}

#[tokio::test]
async fn join_feeds_returns_once_the_hub_stopped_and_the_streams_ended() {
    let (_directory, home) = home();
    let hub = Hub::start(&home);
    let _open = events_response(&hub);
    let _another = events_response(&hub);

    hub.stop();

    tokio::time::timeout(ENDS_WITHIN, hub.join_feeds())
        .await
        .expect("every feed task ends after the stop");
}

#[test]
fn watching_a_path_without_a_file_name_is_refused() {
    let (changes, _receiver) = broadcast::channel(CHANNEL_CAPACITY);

    let result = watch(Path::new("/"), changes);

    assert!(matches!(result, Err(WatchError::NoFileName)));
}

#[test]
fn watching_a_missing_directory_is_refused_with_its_path() {
    let (changes, _receiver) = broadcast::channel(CHANNEL_CAPACITY);
    let (directory, _home) = home();
    let missing = directory.path().join("missing");

    let result = watch(&missing.join("state.json"), changes);

    assert!(matches!(result, Err(WatchError::Watch { path, .. }) if path == missing));
}

/// A log writer that keeps what it is given, shared with the test that reads it.
#[derive(Clone, Default)]
struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_watcher_that_cannot_start_is_reported_once_as_a_warning() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .with_ansi(false)
        .finish();
    let (directory, _home) = home();
    let missing: AbsolutePath = directory.path().join("missing").to_str().unwrap().parse().unwrap();
    let home = Home::new(&missing);

    tracing::subscriber::with_default(subscriber, || {
        let _hub = Hub::start(&home);
    });

    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("WARN"), "{text}");
    assert!(text.contains("state.json changes are not seen"), "{text}");
}

#[test]
fn the_warning_of_a_watcher_that_cannot_start_names_the_systems_reason() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .with_ansi(false)
        .finish();
    let (directory, _home) = home();
    let missing: AbsolutePath = directory.path().join("missing").to_str().unwrap().parse().unwrap();
    let home = Home::new(&missing);

    tracing::subscriber::with_default(subscriber, || {
        let _hub = Hub::start(&home);
    });

    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("No path was found"), "{text}");
}

/// A subscriber that writes into the returned buffer, for the current thread until the guard is dropped.
fn capture_logs() -> (Captured, tracing::subscriber::DefaultGuard) {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .with_ansi(false)
        .finish();
    (captured, tracing::subscriber::set_default(subscriber))
}

#[tokio::test]
async fn join_feeds_reports_a_feed_task_that_panicked() {
    let (captured, _guard) = capture_logs();
    let (_directory, home) = home();
    let hub = Hub::start(&home);
    hub.feeds().spawn(async { panic!("a feed that failed") });

    hub.join_feeds().await;

    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("ERROR"), "{text}");
    assert!(text.contains("an event stream task failed"), "{text}");
}

#[tokio::test]
async fn a_new_stream_reports_a_feed_task_that_panicked_since_the_last_one() {
    let (captured, _guard) = capture_logs();
    let (_directory, home) = home();
    let hub = Hub::start(&home);
    hub.feeds().spawn(async { panic!("a feed that failed") });
    // The test's runtime runs one thread: the spawned task has ended when the test resumes after a yield.
    tokio::task::yield_now().await;

    let _open = events_response(&hub);

    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("an event stream task failed"), "{text}");
}
