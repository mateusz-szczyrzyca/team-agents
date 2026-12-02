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
