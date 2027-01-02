//! Unit tests of the blocker wait of a restart.

use std::time::Duration;

use agent_core::hostctl::{HostOutcome, RestartMode};

use super::restart_units;
use crate::commands::hostctl::serve::tests::{service_with_wait, spawn_blocking_daemon};

/// A plain restart takes its own deadline from the configured wait, not one shared with another pass.
#[tokio::test(start_paused = true)]
async fn a_plain_restart_takes_its_own_deadline() {
    let dir = tempfile::tempdir().expect("temp dir");
    let service = service_with_wait(dir.path(), 1);
    let daemon = spawn_blocking_daemon(&service.daemon_socket);
    let start = tokio::time::Instant::now();
    let reply = restart_units(RestartMode::Wait, &service).await;
    let elapsed = start.elapsed();
    daemon.abort();
    assert_eq!(reply.outcome, HostOutcome::Refused, "{}", reply.text);
    assert!(reply.text.contains("still blocked after 1 minutes"), "{}", reply.text);
    assert_eq!(
        elapsed,
        Duration::from_secs(60),
        "the restart waits its own wait_minutes from now"
    );
}
