//! Repository attribution includes request-owned runs after their live bookkeeping is removed.

use std::path::{Path, PathBuf};

use agent_core::history::{AgentIdentity, RunStart, RunWhy};
use agent_core::ids::BranchName;
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::state::CommitId;
use agent_core::status::TaskStatus;
use agent_runtime::git::{CommitIdentity, Git, GitError, GitOperation};

use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::fixtures::{at, repo, run, task, team_id};

/// The same run-start record the pool dispatch records before spawning a worker.
fn pool_start(daemon: &Daemon, number: u32) -> RunStart {
    RunStart {
        run: run(number),
        team: team_id(0),
        task: task(number),
        at: at(number),
        agent: AgentIdentity {
            name: "claude-2".into(),
            tier: Tier::Worker,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Worker,
        rounds: Vec::new(),
        why: RunWhy::Request { asked_by: None },
        prompt: "Work".into(),
        worktree: daemon.home.absolute_root().clone(),
        branch: "main".parse().unwrap(),
        session: None,
    }
}

#[tokio::test]
async fn moved_base_warning_attributes_the_later_pool_run_after_it_finishes() {
    let mut state = pair_state();
    let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member.begin_run(run(1), at(0), None).unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.record_pool_run_start(pool_start(&daemon, 4));
    assert_eq!(owner.last_base_task(&repo()), Some(task(4).as_str()));

    // Settlement removes these live maps; attribution must have independent ownership.
    owner.serving.clear();
    owner.pool_dispatch.run_teams.clear();
    assert_eq!(owner.last_base_task(&repo()), Some(task(4).as_str()));

    owner.parts.state.remove_team(&team_id(0)).unwrap();
    assert_eq!(owner.last_base_task(&repo()), Some(task(4).as_str()));
    assert_eq!(owner.last_base_task(&"elsewhere".parse().unwrap()), None);
}

#[tokio::test]
async fn a_newer_member_run_supersedes_the_retained_pool_run_for_the_warning() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.record_pool_run_start(pool_start(&daemon, 4));
    owner.record_pool_run_start(pool_start(&daemon, 3));
    assert_eq!(owner.last_base_task(&repo()), Some(task(4).as_str()));

    let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member.begin_run(run(5), at(5), None).unwrap();
    assert_eq!(owner.last_base_task(&repo()), Some(task(1).as_str()));
}

/// Counts top-level Git commands, excluding transport children of fetch and ls-remote.
fn remote_calls(path: &Path) -> (usize, usize) {
    let records = std::fs::read_to_string(path).unwrap();
    let mut lookups = 0;
    let mut fetches = 0;
    for line in records.lines() {
        let record: serde_json::Value = serde_json::from_str(line).unwrap();
        if record["event"] != "start" {
            continue;
        }
        let args = record["argv"].as_array().unwrap();
        lookups += usize::from(args.iter().any(|arg| arg == "ls-remote"));
        fetches += usize::from(args.iter().any(|arg| arg == "fetch"));
    }
    (lookups, fetches)
}

/// Runs `git` in `dir` with the test configuration and returns its trimmed output; a failed command fails the test.
fn raw(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fake")
        .env("GIT_AUTHOR_EMAIL", "fake@example.com")
        .env("GIT_COMMITTER_NAME", "Fake")
        .env("GIT_COMMITTER_EMAIL", "fake@example.com")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// A bare origin with one commit on `main`, a checkout of it, and a `Git` on the checkout whose commands are traced
/// to `trace`. `first` is the origin's tip at the start.
struct Rig {
    /// The temporary directory holding everything below.
    dir: tempfile::TempDir,
    /// The checkout that pushes to `origin`.
    checkout: PathBuf,
    /// The bare repository the daemon reads as its server.
    origin: PathBuf,
    /// The file the traced Git commands are written to.
    trace: PathBuf,
    /// The handle the owner reads the base through.
    git: Git,
    /// The origin's `main` before any push.
    first: CommitId,
}

/// Builds a [`Rig`] with one commit on `main`.
fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let checkout = dir.path().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    raw(&checkout, &["init", "-q", "-b", "main"]);
    raw(&checkout, &["commit", "-qm", "Remote base", "--allow-empty"]);
    let first: CommitId = raw(&checkout, &["rev-parse", "HEAD"]).parse().unwrap();
    let origin = dir.path().join("origin.git");
    raw(
        dir.path(),
        &[
            "clone",
            "-q",
            "--bare",
            checkout.to_str().unwrap(),
            origin.to_str().unwrap(),
        ],
    );
    raw(&checkout, &["remote", "add", "origin", origin.to_str().unwrap()]);
    let trace = dir.path().join("git.jsonl");
    let git = Git::new(
        checkout.to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Fake".into(), "fake@example.com".into(), None),
    )
    .with_env("GIT_TRACE2_EVENT".parse().unwrap(), trace.to_str().unwrap())
    .with_env("GIT_CONFIG_GLOBAL".parse().unwrap(), "/dev/null")
    .with_env("GIT_CONFIG_NOSYSTEM".parse().unwrap(), "1");
    Rig {
        dir,
        checkout,
        origin,
        trace,
        git,
        first,
    }
}

/// Commits an empty change on the checkout, pushes it to `origin`, and returns the new tip.
fn push_new_tip(rig: &Rig) -> CommitId {
    raw(&rig.checkout, &["commit", "-qm", "Remote advanced", "--allow-empty"]);
    raw(&rig.checkout, &["push", "-q", "origin", "main"]);
    raw(&rig.checkout, &["rev-parse", "HEAD"]).parse().unwrap()
}

/// The base branch the reads of these tests name.
fn main_branch() -> BranchName {
    "main".parse().unwrap()
}

#[tokio::test]
async fn two_base_tips_of_one_repository_in_one_pass_ask_the_server_once() {
    let rig = rig();
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    owner.base_tips.open();
    assert_eq!(
        owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(),
        rig.first
    );
    assert_eq!(
        owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(),
        rig.first
    );
    assert_eq!(remote_calls(&rig.trace), (1, 1));
}

#[tokio::test]
async fn a_new_pass_asks_the_server_again() {
    let rig = rig();
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    owner.base_tips.open();
    assert_eq!(
        owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(),
        rig.first
    );
    assert_eq!(
        owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(),
        rig.first
    );
    assert_eq!(remote_calls(&rig.trace), (1, 1));
    owner.base_tips.close();

    let next = push_new_tip(&rig);
    owner.base_tips.open();
    assert_eq!(owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(), next);
    assert_eq!(remote_calls(&rig.trace), (2, 2));
}

#[tokio::test]
async fn outside_a_pass_every_base_tip_asks_the_server() {
    let rig = rig();
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(
        owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(),
        rig.first
    );
    assert_eq!(
        owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(),
        rig.first
    );
    assert_eq!(remote_calls(&rig.trace), (2, 2));
}

#[tokio::test]
async fn a_merge_forgets_the_base_tip_of_its_repository_within_the_pass() {
    let rig = rig();
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    owner.base_tips.open();
    assert_eq!(
        owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(),
        rig.first
    );
    assert_eq!(remote_calls(&rig.trace), (1, 1));

    let merged = push_new_tip(&rig);
    // Without the forget the pass keeps the commit it read before the merge.
    assert_eq!(
        owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(),
        rig.first
    );
    assert_eq!(remote_calls(&rig.trace), (1, 1));

    owner.forget_base_tip(&repo());
    assert_eq!(owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(), merged);
    assert_eq!(remote_calls(&rig.trace), (2, 2));
}

#[tokio::test]
async fn a_failed_lookup_is_not_kept() {
    let rig = rig();
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    owner.base_tips.open();
    let hidden = rig.dir.path().join("hidden.git");
    std::fs::rename(&rig.origin, &hidden).unwrap();
    let error = owner
        .base_tip(&repo(), &rig.git, &main_branch())
        .await
        .expect_err("the origin is unreachable");
    assert!(
        matches!(
            error,
            GitError::Failed {
                operation: GitOperation::Fetch,
                ..
            }
        ),
        "{error:?}"
    );

    std::fs::rename(&hidden, &rig.origin).unwrap();
    assert_eq!(
        owner.base_tip(&repo(), &rig.git, &main_branch()).await.unwrap(),
        rig.first
    );
    assert_eq!(remote_calls(&rig.trace), (2, 1));
}

#[tokio::test]
async fn team_life_leaves_the_base_tip_memo_closed() {
    let rig = rig();
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.team_life().await.unwrap();
    owner.base_tips.keep(&repo(), &main_branch(), &rig.first);
    assert_eq!(owner.base_tips.get(&repo(), &main_branch()), None);
}

#[tokio::test]
async fn team_life_leaves_the_base_tip_memo_closed_when_it_returns_early() {
    let rig = rig();
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.shutdown.cancel();
    owner.team_life().await.unwrap();
    owner.base_tips.keep(&repo(), &main_branch(), &rig.first);
    assert_eq!(owner.base_tips.get(&repo(), &main_branch()), None);
}

#[test]
fn forgetting_one_repository_keeps_the_others_and_forgets_every_base_branch_of_it() {
    let memo = super::PassBaseTips::default();
    memo.open();
    let other: agent_core::config::RepoName = "elsewhere".parse().unwrap();
    let dev: BranchName = "dev".parse().unwrap();
    let on_main: CommitId = "1".repeat(40).parse().unwrap();
    let on_dev: CommitId = "2".repeat(40).parse().unwrap();
    let elsewhere: CommitId = "3".repeat(40).parse().unwrap();
    memo.keep(&repo(), &main_branch(), &on_main);
    memo.keep(&repo(), &dev, &on_dev);
    memo.keep(&other, &main_branch(), &elsewhere);
    assert_eq!(memo.get(&repo(), &main_branch()), Some(on_main.clone()));
    assert_eq!(memo.get(&repo(), &dev), Some(on_dev.clone()));

    memo.forget(&repo());
    assert_eq!(memo.get(&repo(), &main_branch()), None);
    assert_eq!(memo.get(&repo(), &dev), None);
    assert_eq!(memo.get(&other, &main_branch()), Some(elsewhere));
}
