//! Output capture finishes even when a descendant retains an inherited pipe.

use super::*;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[tokio::test(start_paused = true)]
async fn census_output_drain_is_bounded_after_the_command_ends() {
    for outcome in [GateOutcome::Passed, GateOutcome::TimedOut] {
        let dir = tempfile::tempdir().unwrap();
        let (stdout, _held_stdout) = pipe().unwrap();
        let (stderr, _held_stderr) = pipe().unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            capture(
                std::future::ready(Ok(outcome)),
                (stdout, &dir.path().join("stdout.log")),
                (stderr, &dir.path().join("stderr.log")),
            ),
        )
        .await;
        assert!(
            matches!(result, Ok(Err(GateError::Output { source })) if source.kind() == io::ErrorKind::TimedOut),
            "capture must refuse retained pipes before the outer deadline"
        );
    }
}

/// A stream the capture drains, and the writer a test feeds it through.
fn stream_pair() -> (tokio::net::UnixStream, tokio::net::UnixStream) {
    let (reader, writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    writer.set_nonblocking(true).unwrap();
    (
        tokio::net::UnixStream::from_std(reader).unwrap(),
        tokio::net::UnixStream::from_std(writer).unwrap(),
    )
}

#[tokio::test]
async fn output_of_exactly_the_capture_limit_is_kept_whole() {
    let dir = tempfile::tempdir().unwrap();
    let (stdout, mut writer) = stream_pair();
    let (stderr, stderr_writer) = stream_pair();
    drop(stderr_writer);
    let bytes = vec![b'x'; CAPTURE_BYTES];
    let feeding = tokio::spawn(async move { writer.write_all(&bytes).await });

    let output = capture_halting(
        CancellationToken::new(),
        std::future::ready(Ok(GateOutcome::Passed)),
        (stdout, &dir.path().join("stdout.log")),
        (stderr, &dir.path().join("stderr.log")),
    )
    .await
    .unwrap();

    feeding.await.unwrap().unwrap();
    assert_eq!(output.stdout.len(), CAPTURE_BYTES);
}

#[tokio::test]
async fn stderr_of_exactly_the_capture_limit_is_kept_whole() {
    let dir = tempfile::tempdir().unwrap();
    let (stdout, stdout_writer) = stream_pair();
    let (stderr, mut writer) = stream_pair();
    drop(stdout_writer);
    let bytes = vec![b'x'; CAPTURE_BYTES];
    let feeding = tokio::spawn(async move { writer.write_all(&bytes).await });

    let output = capture_halting(
        CancellationToken::new(),
        std::future::ready(Ok(GateOutcome::Passed)),
        (stdout, &dir.path().join("stdout.log")),
        (stderr, &dir.path().join("stderr.log")),
    )
    .await
    .unwrap();

    feeding.await.unwrap().unwrap();
    assert_eq!(output.stderr.len(), CAPTURE_BYTES);
}

#[tokio::test]
async fn masked_capture_does_not_stop_at_the_capture_limit_or_keep_raw_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let (stdout, mut writer) = stream_pair();
    let (stderr, stderr_writer) = stream_pair();
    drop(stderr_writer);
    let token = b"mask-me-7a1b";
    let secret = Secret::try_from(String::from_utf8(token.to_vec()).unwrap()).unwrap();
    let mut bytes = vec![b'x'; CAPTURE_BYTES + 1];
    for line in bytes.chunks_mut(4096) {
        if let Some(last) = line.last_mut() {
            *last = b'\n';
        }
    }
    bytes[..token.len()].copy_from_slice(token);
    let feeding = tokio::spawn(async move { writer.write_all(&bytes).await });
    let log_path = dir.path().join("stdout.log");

    let output = capture_halting_masked(
        CancellationToken::new(),
        std::future::ready(Ok(GateOutcome::Passed)),
        (stdout, &log_path),
        (stderr, &dir.path().join("stderr.log")),
        Some(&secret),
    )
    .await
    .unwrap();

    feeding.await.unwrap().unwrap();
    assert!(output.stdout.is_empty(), "masked capture keeps no raw bytes");
    assert!(output.stderr.is_empty(), "masked capture keeps no raw stderr");
    let log = std::fs::read(&log_path).unwrap();
    assert_eq!(log.len(), CAPTURE_BYTES + 1 - token.len() + 3);
    assert!(!log.windows(token.len()).any(|window| window == token));
}

#[tokio::test]
async fn output_over_the_capture_limit_is_refused_and_halts_its_command() {
    for over_stdout in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let halt = CancellationToken::new();
        let (stopped_tx, stopped_rx) = tokio::sync::oneshot::channel();
        let command = {
            let halt = halt.clone();
            async move {
                halt.cancelled().await;
                stopped_tx.send(()).unwrap();
                Err(GateError::Cancelled)
            }
        };
        let (stdout, stdout_writer) = stream_pair();
        let (stderr, stderr_writer) = stream_pair();
        // The stream that is within the limit stays open, so the refused stream is the one that ends the wait.
        let (flooding, _kept_open) = if over_stdout {
            (stdout_writer, stderr_writer)
        } else {
            (stderr_writer, stdout_writer)
        };
        let bytes = vec![b'x'; CAPTURE_BYTES + 1];
        let feeding = tokio::spawn(async move {
            let mut flooding = flooding;
            flooding.write_all(&bytes).await
        });

        let result = tokio::time::timeout(
            Duration::from_secs(20),
            capture_halting(
                halt,
                command,
                (stdout, &dir.path().join("stdout.log")),
                (stderr, &dir.path().join("stderr.log")),
            ),
        )
        .await;
        feeding.abort();

        assert!(
            matches!(result, Ok(Err(GateError::OutputLimit))),
            "over_stdout {over_stdout}: a stream over the limit is refused with its own error"
        );
        assert!(
            stopped_rx.await.is_ok(),
            "over_stdout {over_stdout}: the supervised command is halted, not dropped"
        );
    }
}
