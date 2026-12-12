//! The repository a prune of merged snapshots runs git in is never a worktree without an identity record (#809).

use std::path::{Path, PathBuf};
use std::process::Command;

use agent_core::config::AbsolutePath;
use agent_core::log::LogEvent;
use agent_runtime::git::identity::{capture, record_path};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::prelude::*;

use super::super::fixture::{Daemon, LogEvents, pair_state};
use crate::fixtures::{repo, task};

/// Runs git in `dir` with a fixed identity and no user or system configuration; fails the test when git fails.
fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("/usr/bin/git")
        .current_dir(dir)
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
}

/// A repository checkout with one commit, in the home's directory.
fn checkout(daemon: &Daemon) -> PathBuf {
    let checkout = daemon.home.root().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    git(&checkout, &["init", "-q", "-b", "main"]);
    std::fs::write(checkout.join("README.md"), "base\n").unwrap();
    git(&checkout, &["add", "README.md"]);
    git(&checkout, &["commit", "-q", "-m", "Base"]);
    checkout
}

/// A linked worktree of `checkout` for task `n`, with no identity record: one made before records existed.
fn legacy_worktree(daemon: &Daemon, checkout: &Path, n: u32) -> PathBuf {
    let worktree = daemon.home.worktree_dir(&repo(), &task(n));
    std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    git(
        checkout,
        &["worktree", "add", "-q", "--detach", worktree.to_str().unwrap(), "main"],
    );
    assert!(!record_path(&daemon.home, &worktree).unwrap().try_exists().unwrap());
    worktree
}

/// Saves `checkout` as the recorded checkout of the repository.
fn save_checkout(daemon: &Daemon, checkout: &Path) {
    let file = daemon.home.snapshot_checkout_file(&repo());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, format!("{}\n", checkout.display())).unwrap();
}

#[tokio::test]
async fn merged_prune_uses_saved_checkout_when_only_a_legacy_worktree_is_left() {
    let daemon = Daemon::new(&pair_state(), None);
    let checkout = checkout(&daemon);
    legacy_worktree(&daemon, &checkout, 1);
    save_checkout(&daemon, &checkout);
    let (owner, _sinks) = daemon.bare_owner().await;

    let found = owner.checkout_of_repo(&repo()).await;

    let expected: AbsolutePath = checkout.to_str().unwrap().parse().unwrap();
    assert_eq!(found, Some(expected));
}

#[tokio::test]
async fn merged_prune_skips_a_legacy_worktree_for_a_recorded_one() {
    let daemon = Daemon::new(&pair_state(), None);
    let checkout = checkout(&daemon);
    legacy_worktree(&daemon, &checkout, 1);
    let recorded = legacy_worktree(&daemon, &checkout, 2);
    capture(&daemon.home, &recorded).unwrap();
    let (owner, _sinks) = daemon.bare_owner().await;

    let found = owner.checkout_of_repo(&repo()).await;

    let expected: AbsolutePath = recorded.to_str().unwrap().parse().unwrap();
    assert_eq!(found, Some(expected));
}

#[tokio::test]
async fn remembering_checkouts_reaches_a_recorded_worktree_behind_a_legacy_one() {
    let daemon = Daemon::new(&pair_state(), None);
    let checkout = checkout(&daemon);
    legacy_worktree(&daemon, &checkout, 1);
    let recorded = legacy_worktree(&daemon, &checkout, 2);
    capture(&daemon.home, &recorded).unwrap();
    let file = daemon.home.snapshot_checkout_file(&repo());
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let before = owner.parts.state.to_json().unwrap();
    let events = LogEvents::default();

    owner
        .remember_checkouts()
        .with_subscriber(tracing_subscriber::registry().with(events.clone()))
        .await;
    owner.drain_git_refusals().await.unwrap();

    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        format!("{}\n", checkout.display())
    );
    assert_eq!(events.named(LogEvent::SnapshotFailed.as_str()), Vec::new());
    assert_eq!(owner.parts.state.to_json().unwrap(), before);
}
