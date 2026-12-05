//! The fake GitHub's failure that starts after a number of calls: it starts under the lock that answers the requests.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::fake_github::FakeGitHub;

/// The status the fake answers `method` `target` with.
async fn status_of(fake: &FakeGitHub, method: &str, target: &str) -> u16 {
    let address = fake.url().trim_start_matches("http://").to_owned();
    let mut stream = TcpStream::connect(&address).await.unwrap();
    let request =
        format!("{method} {target} HTTP/1.1\r\nHost: {address}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or_else(|| panic!("no status in {answer:?}"))
}

#[tokio::test]
async fn a_failure_armed_after_two_calls_starts_with_the_request_that_follows_the_second() {
    let origin = tempfile::tempdir().unwrap();
    let fake = FakeGitHub::start(origin.path()).await.unwrap();
    fake.fail_calls_after(
        ("PUT", "/repos/o/r/pulls/1/merge", 2),
        ("GET", "/repos/o/r/pulls/1", 503),
    );

    status_of(&fake, "PUT", "/repos/o/r/pulls/1/merge").await;
    let before_the_second = status_of(&fake, "GET", "/repos/o/r/pulls/1").await;
    status_of(&fake, "PUT", "/repos/o/r/pulls/1/merge").await;
    let after_the_second = status_of(&fake, "GET", "/repos/o/r/pulls/1").await;
    let other_call = status_of(&fake, "GET", "/repos/o/r/pulls/2").await;

    assert_ne!(before_the_second, 503);
    assert_eq!(after_the_second, 503);
    assert_ne!(other_call, 503);
}
