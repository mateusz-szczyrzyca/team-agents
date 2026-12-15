//! Daemon owner tests for the hosted bus inputs refused under a writable place on a Landlock host.

use std::time::Duration;

use agent_core::status::TaskStatus;
use agent_runtime::sandbox::{KernelSupport, LandlockCapabilities, SupportedScopes};
use tokio::sync::mpsc;

use super::fixture::{Daemon, pair_state};
use crate::fixtures::{repo, task};

#[tokio::test]
async fn daemon_refuses_hosted_bus_inputs_under_a_writable_place_when_landlock_is_present() {
    let daemon = Daemon::new(&pair_state(), None);
    let wt = daemon.home.worktree_dir(&repo(), &task(1));
    crate::recorded_worktree::create(&daemon.home, &wt, "fixture\n");
    std::fs::create_dir_all(&wt).expect("create worktree");
    let git_init = std::process::Command::new("git")
        .args(["status", "--short"])
        .current_dir(&wt)
        .status()
        .expect("git init");
    assert!(git_init.success());
    // A sandboxed claude run needs its CLI directory named by its account (item 4.1); the directory lies beside the
    // home, not under it.
    let claude_dir = tempfile::tempdir().expect("claude config dir");
    let config = std::fs::read_to_string(daemon.home.config_file()).expect("read config");
    let config = config.replacen(
        "[agents.claude-1]\ncli = \"claude\"\n",
        "[agents.claude-1]\ncli = \"claude\"\naccount = \"claude\"\n",
        1,
    );
    std::fs::write(
        daemon.home.config_file(),
        format!(
            "{config}\n[sandbox]\nmode = \"full\"\n[accounts.claude]\nowner = \"claude\"\n[accounts.claude.env]\nCLAUDE_CONFIG_DIR = \"{}\"\n",
            claude_dir.path().display()
        ),
    )
    .expect("write sandbox config");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.engine = owner
        .parts
        .engine
        .with_kernel_support(KernelSupport::Landlock(LandlockCapabilities {
            fs_write: true,
            fs_read: true,
            ioctl_dev: true,
            scopes: SupportedScopes {
                signals: true,
                abstract_sockets: true,
                unix_paths: true,
            },
        }));
    let (notices_tx, mut deliveries) = mpsc::channel(16);
    owner.parts.notices = notices_tx;
    let store = std::sync::Arc::clone(&owner.parts.store);

    let (tx, rx) = mpsc::channel(8);
    let handle = tokio::spawn(owner.run(rx));

    let body = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let received = deliveries.recv().await.expect("notice channel closed");
            if received.task == task(1) {
                break received.notification.body().to_owned();
            }
        }
    })
    .await
    .expect("timed out waiting for RunFailed notice");

    drop(tx);
    handle.await.expect("owner task joined").expect("owner exited cleanly");

    assert!(
        body.contains("hosted bus inputs overlap writable place"),
        "notice should name the overlapping place: {body}"
    );
    let state = store.load().await.expect("load state");
    let found = state.find_task(&task(1)).expect("task 1 exists");
    assert_eq!(found.member.status(), TaskStatus::Failed);
}
