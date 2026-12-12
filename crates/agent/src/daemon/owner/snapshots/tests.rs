//! Checkout lookup preserves legacy metadata and still remembers independently recorded worktrees.

use std::path::PathBuf;
use std::process::Command;

use agent_core::config::AbsolutePath;
use agent_core::log::LogEvent;
use agent_runtime::git::identity::{capture, record_path};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::prelude::*;

use super::super::fixture::{Daemon, LogEvents, pair_state};
use crate::fixtures::{repo, task};

/// Creates a real linked worktree without ever creating an identity record.
fn legacy_worktree(daemon: &Daemon) -> (PathBuf, AbsolutePath) {
    let checkout = daemon.home.root().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("/usr/bin/git")
            .current_dir(&checkout)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(checkout.join("README.md"), "base\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-q", "-m", "Base"]);
    let worktree = daemon.home.worktree_dir(&repo(), &task(2));
    std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    git(&["worktree", "add", "-q", "--detach", worktree.to_str().unwrap(), "main"]);
    assert!(!record_path(&daemon.home, &worktree).unwrap().try_exists().unwrap());
    (checkout, worktree.to_str().unwrap().parse().unwrap())
}

#[tokio::test]
async fn snapshot_checkout_lookup_skips_legacy_worktree_without_failure_or_metadata_changes() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let (_checkout, worktree) = legacy_worktree(&daemon);
    let file = daemon.home.snapshot_checkout_file(&repo());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    // Keep distinct bytes so a lookup that rewrites the saved checkout is observable.
    let saved = b"/previous/trusted-checkout\n";
    std::fs::write(&file, saved).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let before = owner.parts.state.to_json().unwrap();
    let events = LogEvents::default();

    owner
        .remember_checkout(&worktree)
        .with_subscriber(tracing_subscriber::registry().with(events.clone()))
        .await;
    owner.drain_git_refusals().await.unwrap();

    assert_eq!(events.named(LogEvent::SnapshotFailed.as_str()), Vec::new());
    assert_eq!(owner.parts.state.to_json().unwrap(), before);
    assert_eq!(std::fs::read(&file).unwrap(), saved);
    assert!(
        !record_path(&daemon.home, worktree.as_path())
            .unwrap()
            .try_exists()
            .unwrap()
    );
}

#[tokio::test]
async fn snapshot_checkout_lookup_writes_checkout_for_recorded_worktree() {
    let daemon = Daemon::new(&pair_state(), None);
    let (checkout, worktree) = legacy_worktree(&daemon);
    capture(&daemon.home, worktree.as_path()).unwrap();
    let file = daemon.home.snapshot_checkout_file(&repo());
    assert!(!file.try_exists().unwrap());
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let before = owner.parts.state.to_json().unwrap();
    let events = LogEvents::default();

    owner
        .remember_checkout(&worktree)
        .with_subscriber(tracing_subscriber::registry().with(events.clone()))
        .await;
    owner.drain_git_refusals().await.unwrap();

    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        format!("{}\n", checkout.display())
    );
    assert_eq!(events.named(LogEvent::SnapshotFailed.as_str()), Vec::new());
    assert_eq!(owner.parts.state.to_json().unwrap(), before);
    assert!(
        record_path(&daemon.home, worktree.as_path())
            .unwrap()
            .try_exists()
            .unwrap()
    );
}
