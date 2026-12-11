//! Output capture finishes even when a descendant retains an inherited pipe.

use super::*;
use std::time::Duration;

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
