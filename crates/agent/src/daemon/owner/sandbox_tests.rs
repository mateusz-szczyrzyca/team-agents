//! Daemon owner tests for Landlock sandbox failure handling.

use std::time::Duration;

use std::str::FromStr;

use agent_core::ids::{AgentName, BranchName};
use agent_core::status::TaskStatus;
use agent_runtime::sandbox::KernelSupport;
use tokio::sync::mpsc;

use super::fixture::{Daemon, pair_state};
use crate::fixtures::{repo, task};

#[tokio::test]
async fn daemon_fails_sandboxed_task_with_run_failed_notice_when_kernel_lacks_landlock() {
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
    owner.parts.engine = owner.parts.engine.with_kernel_support(KernelSupport::NoLandlock);
    let (notices_tx, mut deliveries) = mpsc::channel(16);
    owner.parts.notices = notices_tx;
    let store = std::sync::Arc::clone(&owner.parts.store);

    let (tx, rx) = mpsc::channel(8);
    let handle = tokio::spawn(owner.run(rx));

    let body = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let received = deliveries.recv().await.expect("notice channel closed");
            if received.subject.task() == Some(&task(1)) {
                break received.notification.body().to_owned();
            }
        }
    })
    .await
    .expect("timed out waiting for RunFailed notice");

    drop(tx);
    handle.await.expect("owner task joined").expect("owner exited cleanly");

    assert!(body.contains("Landlock"), "notice should name Landlock: {body}");
    assert!(
        body.contains("sandbox = \"off\""),
        "notice should explain how to disable sandbox: {body}"
    );
    let state = store.load().await.expect("load state");
    let found = state.find_task(&task(1)).expect("task 1 exists");
    assert_eq!(found.member.status(), TaskStatus::Failed);
}

#[tokio::test]
async fn a_pool_worker_context_names_the_base_branch_of_its_repository() {
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let worker = AgentName::from_str("worker-1").expect("agent");

    let ctx = owner.sandbox_context_for_worker(&worker, &task(1), &repo());

    assert_eq!(
        ctx.base_branch,
        Some(BranchName::from_str("main").expect("branch")),
        "the pool worker's run must fetch the base of the repository its requester works on"
    );
}
