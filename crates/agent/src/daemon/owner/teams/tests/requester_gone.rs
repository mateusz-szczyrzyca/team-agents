//! A claimed pool request whose requester task is gone is failed, not requeued; another dispatch error still requeues.

use std::num::NonZeroU64;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use agent_core::ids::TaskId;
use agent_runtime::agentbus::{DelegationRequest, DelegationStatus, RequestId};

use super::super::Taken;
use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::fixtures::task;

/// A request whose requester is `from_task`, as the pool would claim it.
fn request(from_task: TaskId) -> DelegationRequest {
    DelegationRequest {
        id: RequestId::new(NonZeroU64::new(1).unwrap()),
        from: "claude-1".parse().unwrap(),
        from_task,
        repo: "team-agents".parse().unwrap(),
        branch: "main".parse().unwrap(),
        worktree: PathBuf::from("/nonexistent/worktree"),
        request: "Inspect the files".to_owned(),
        context: String::new(),
        status: DelegationStatus::Queued,
        worker: Some("glm-1".parse().unwrap()),
        helper_task: None,
        summary: String::new(),
    }
}

/// A daemon whose bus records every `helper-set` call in `set.log` and exits successfully.
fn daemon_with_recording_bus(dir: &std::path::Path) -> Daemon {
    let bus = dir.join("bus");
    std::fs::write(
        &bus,
        "#!/bin/sh\ncase \"$*\" in\n*helper-set*) printf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/set.log\" ;;\n*) exit 1 ;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    Daemon::new(&pair_state(), Some(&bus))
}

#[tokio::test]
async fn a_claimed_request_of_a_gone_task_is_failed_not_requeued() {
    let scripts = tempfile::tempdir().unwrap();
    let daemon = daemon_with_recording_bus(scripts.path());
    let task_dir = daemon.home.task_dir(&task(59));
    std::fs::create_dir_all(&task_dir).unwrap();
    let note = task_dir.join("worker-wait-1.json");
    std::fs::write(&note, "{}").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let taken = owner
        .dispatch_pool_request(&"glm-1".parse().unwrap(), request(task(59)))
        .await;

    assert!(matches!(taken, Taken::Held));
    assert!(!note.exists(), "the wait note was not removed");
    let calls = std::fs::read_to_string(scripts.path().join("set.log")).unwrap();
    assert!(calls.contains("--status failed"), "{calls}");
    assert!(!calls.contains("--status queued"), "{calls}");
    assert!(calls.contains("the requester's task no longer exists"), "{calls}");
}

#[tokio::test]
async fn another_dispatch_error_still_requeues_the_request() {
    let scripts = tempfile::tempdir().unwrap();
    let daemon = daemon_with_recording_bus(scripts.path());
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let taken = owner
        .dispatch_pool_request(&"glm-1".parse().unwrap(), request(task(1)))
        .await;

    assert!(matches!(taken, Taken::Held));
    let calls = std::fs::read_to_string(scripts.path().join("set.log")).unwrap();
    assert!(calls.contains("--status queued"), "{calls}");
    assert!(!calls.contains("--status failed"), "{calls}");
}
