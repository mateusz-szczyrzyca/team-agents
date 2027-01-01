//! `agent remove` in the owner: what a removal of an idle team takes away, what it bundles and what it keeps. The
//! team's worktrees and branches are real git worktrees of a scratch checkout; no GitHub and no CLI is involved.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command as Process;
use std::str::FromStr;

use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
use agent_core::state::{NewRun, RunEnd};
use agent_core::status::RunOutcome;
use agent_runtime::run::{FinishedRun, Progress};

use crate::client::ClientError;
use agent_core::config::AbsolutePath;
use agent_core::ids::{BranchName, ItemId, RoundId};
use agent_core::protocol::{Client, Command, FailureKind, RemoveRequest, Reply};
use agent_core::state::{
    Crew, ItemPhase, Member, MergeMode, PrNumber, PullRequest, RoundEnd, State, TaskListText, TaskRef, Team,
    TeamMembers,
};
use agent_core::status::TaskStatus;

use super::super::fixture::{Daemon, pair_state};
use super::super::plan_told::PlanTextDigest;
use super::super::start::work_branch;
use crate::fixtures::{at, member, normal, repo, task, team_id};

/// Runs git in `dir` with a fixed identity and returns its standard output.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Process::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// The absolute path of `path`, as the reply and the state name it.
fn abs(path: &Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
}

/// A checkout of the repository on `main` with one commit.
fn checkout() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(dir.path().join("README.md"), "read me\n").unwrap();
    git(dir.path(), &["add", "README.md"]);
    git(dir.path(), &["commit", "-q", "-m", "first"]);
    dir
}

/// The branch of the member of `task_number` in `state`, as the owner names it.
fn branch_of(state: &State, task_number: u32) -> BranchName {
    let TaskRef { team, member, .. } = state.find_task(&task(task_number)).unwrap();
    work_branch(team, member).unwrap()
}

/// A worktree of `checkout` at `path` on a new branch `branch` made from `main`.
fn worktree(home: &agent_runtime::store::Home, checkout: &Path, path: &Path, branch: &BranchName) {
    git(
        checkout,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch.as_str(),
            path.to_str().unwrap(),
            "main",
        ],
    );
    agent_runtime::git::identity::capture(home, path).unwrap();
}

/// The state of [`pair_state`] with a second team, team 1 of tasks 3 and 4, which shares the agent `claude-1` with
/// team 0 and is not removed.
fn two_teams() -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(3, normal("claude-1")),
        members: vec![Member::new(task(4), normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let team = Team::new(
        team_id(1),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Fix the typo in the README.\n".to_owned()).unwrap(),
        crew,
    );
    let mut state = pair_state();
    state.insert_team(team).unwrap();
    state
}

/// A team's worktrees: task `first` has a commit of its own on its branch, task `first + 1` has none and one changed
/// tracked file. Each task has a directory with a file in it.
fn make_team_files(daemon: &Daemon, checkout: &Path, state: &State, first: u32) -> (BranchName, BranchName) {
    let first_branch = branch_of(state, first);
    let second_branch = branch_of(state, first + 1);
    let first_dir = daemon.home.worktree_dir(&repo(), &task(first));
    let second_dir = daemon.home.worktree_dir(&repo(), &task(first + 1));
    std::fs::create_dir_all(first_dir.parent().unwrap()).unwrap();
    worktree(&daemon.home, checkout, &first_dir, &first_branch);
    worktree(&daemon.home, checkout, &second_dir, &second_branch);
    std::fs::write(first_dir.join("work.txt"), "unmerged\n").unwrap();
    git(&first_dir, &["add", "work.txt"]);
    git(&first_dir, &["commit", "-q", "-m", "unmerged work"]);
    std::fs::write(second_dir.join("README.md"), "changed and not committed\n").unwrap();
    for number in [first, first + 1] {
        let dir = daemon.home.task_dir(&task(number));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("run.log"), "a run\n").unwrap();
    }
    (first_branch, second_branch)
}

#[tokio::test]
async fn removing_a_team_bundles_its_unmerged_branch_and_takes_its_files_away() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let (unmerged, merged) = make_team_files(&daemon, dir.path(), &state, 1);
    let tip = git(dir.path(), &["rev-parse", unmerged.as_str()]).trim().to_owned();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    let bundle = daemon.home.removed_bundle(&team_id(0));
    assert_eq!(removal.bundle, Some(abs(&bundle)));
    assert_eq!(removal.bundled, vec![unmerged.clone()]);
    let deleted: BTreeSet<BranchName> = removal.branches.iter().cloned().collect();
    assert_eq!(deleted, [unmerged.clone(), merged.clone()].into_iter().collect());
    assert!(removal.freed_bytes > 0);
    assert!(
        removal
            .dirty_worktrees
            .contains(&abs(&daemon.home.worktree_dir(&repo(), &task(2))))
    );
    let heads = git(dir.path(), &["bundle", "list-heads", bundle.to_str().unwrap()]);
    assert!(heads.contains(&format!("{tip} refs/heads/{unmerged}")), "{heads}");
    for number in [1, 2] {
        assert!(!daemon.home.worktree_dir(&repo(), &task(number)).exists());
        assert!(!daemon.home.task_dir(&task(number)).exists());
    }
    assert_eq!(git(dir.path(), &["branch", "--list", unmerged.as_str()]).trim(), "");
    assert_eq!(git(dir.path(), &["branch", "--list", merged.as_str()]).trim(), "");
    assert!(daemon.state().team(&team_id(0)).is_none());
}

#[tokio::test]
async fn removing_a_team_that_is_not_there_is_refused_and_changes_nothing() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let failure = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(7),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap_err();

    assert_eq!(failure.kind, FailureKind::NotFound);
    assert!(daemon.state().team(&team_id(0)).is_some());
}

#[tokio::test]
async fn the_other_team_keeps_its_worktrees_branches_and_files() {
    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let (kept_branch, _) = make_team_files(&daemon, dir.path(), &state, 3);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(daemon.home.worktree_dir(&repo(), &task(3)).join("work.txt").is_file());
    assert!(daemon.home.task_dir(&task(3)).join("run.log").is_file());
    assert_ne!(git(dir.path(), &["branch", "--list", kept_branch.as_str()]).trim(), "");
    assert!(daemon.state().team(&team_id(1)).is_some());
    assert!(daemon.state().team(&team_id(0)).is_none());
}

#[tokio::test]
async fn a_removed_team_stays_removed_when_the_state_is_read_again() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();
    drop(owner);

    let again = daemon.state();

    assert!(again.team(&team_id(0)).is_none());
    assert!(again.find_task(&task(1)).is_none());
}

#[tokio::test]
async fn a_branch_of_the_team_that_the_state_no_longer_names_is_bundled_and_deleted_too() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    // A split part's branch, from before the state named it: its name carries the team's task ID, and it has a commit.
    let historical = BranchName::from_str(&format!("split/{}-part-a", task(1))).unwrap();
    let scratch = dir.path().join("scratch");
    git(
        dir.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            historical.as_str(),
            scratch.to_str().unwrap(),
            "main",
        ],
    );
    std::fs::write(scratch.join("part.txt"), "a part\n").unwrap();
    git(&scratch, &["add", "part.txt"]);
    git(&scratch, &["commit", "-q", "-m", "part a"]);
    let tip = git(dir.path(), &["rev-parse", historical.as_str()]).trim().to_owned();
    git(
        dir.path(),
        &["worktree", "remove", "--force", scratch.to_str().unwrap()],
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(removal.bundled.contains(&historical));
    let bundle = daemon.home.removed_bundle(&team_id(0));
    let heads = git(dir.path(), &["bundle", "list-heads", bundle.to_str().unwrap()]);
    assert!(heads.contains(&format!("{tip} refs/heads/{historical}")), "{heads}");
    assert_eq!(git(dir.path(), &["branch", "--list", historical.as_str()]).trim(), "");
}

/// A daemon whose two tasks, a coordinator and a member of team 0, run CLIs that never end by themselves.
async fn running_pair() -> Daemon {
    let mut daemon = Daemon::new(&pair_state(), None);
    git(&daemon.scenario(1, "busy"), &["branch", "main", "HEAD"]);
    git(&daemon.scenario(2, "busy"), &["branch", "main", "HEAD"]);
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;
    daemon.status_is(2, TaskStatus::Running).await;
    daemon
}

#[tokio::test]
async fn a_team_with_a_run_going_is_refused_without_force_and_keeps_its_runs() {
    let mut daemon = running_pair().await;

    let refused = daemon
        .ask(Command::Remove(RemoveRequest {
            team: team_id(0),
            force: false,
        }))
        .await;

    match refused {
        Err(ClientError::Refused(failure)) => assert_eq!(failure.kind, FailureKind::Conflict),
        other => panic!("a refusal was expected: {other:?}"),
    }
    daemon.status_is(1, TaskStatus::Running).await;
    assert!(daemon.state().team(&team_id(0)).is_some());
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_team_with_a_run_going_is_removed_with_force_after_its_runs_ended() {
    let mut daemon = running_pair().await;

    let reply = daemon
        .ask(Command::Remove(RemoveRequest {
            team: team_id(0),
            force: true,
        }))
        .await
        .unwrap();

    let Reply::Removed { removal } = reply else {
        panic!("a removal was expected: {reply:?}");
    };
    assert_eq!(removal.stopped.len(), 2);
    assert!(daemon.state().team(&team_id(0)).is_none());
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn forced_removal_with_a_supervisor_decider_keeps_it_on_the_stopped_control() {
    use agent_core::decide::control::DecidedBy;
    use agent_core::history::MaxTextBytes;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};
    use agent_runtime::run::RunVerdict;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner = owner.with_history(started.history.clone());
    let round = agent_core::ids::RoundId::derive(&team_id(0), 1);
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round.clone(), None, at(0))
        .unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: "run-20261122-060000-abcd".parse().unwrap(),
                at: at(0),
                session: None,
                rounds: vec![round],
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let cancel = CancellationToken::new();
    let wait_cancel = cancel.clone();
    let handle = owner.runs.spawn(async move {
        wait_cancel.cancelled().await;
        Ok(RunVerdict::Interrupted { session: None })
    });
    owner.running.insert(handle.id(), task(1));
    owner.in_flight.insert(task(1));
    owner.cancels.insert(task(1), cancel.clone());

    let decider = DecidedBy::Supervisor {
        name: "alpha".parse().unwrap(),
    };
    let reply = owner
        .remove_reply(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: true,
            },
            decider.clone(),
        )
        .await
        .unwrap()
        .unwrap();

    assert!(cancel.is_cancelled());
    let Reply::Removed { removal } = reply else {
        panic!("a removal was expected: {reply:?}");
    };
    assert_eq!(removal.stopped, vec![task(1)]);
    started.writer.close().unwrap();
    let connection = rusqlite::Connection::open(daemon.home.history_file()).unwrap();
    let payload: String = connection
        .query_row(
            "SELECT payload FROM history_records WHERE kind = 'controlled'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let event: serde_json::Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(event["decided_by"], serde_json::to_value(&decider).unwrap());
}

#[tokio::test]
async fn a_removal_over_the_socket_of_an_unknown_team_is_refused() {
    let state = pair_state();
    let mut daemon = Daemon::new(&state, None);
    daemon.start().await;

    let refused = daemon
        .ask(Command::Remove(RemoveRequest {
            team: team_id(7),
            force: false,
        }))
        .await;

    match refused {
        Err(ClientError::Refused(failure)) => assert_eq!(failure.kind, FailureKind::NotFound),
        other => panic!("a refusal was expected: {other:?}"),
    }
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_commit_only_a_detached_worktree_holds_is_fetched_back_from_the_bundle_after_the_removal() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    // The reviewer's detached HEAD of task 2: a commit that no branch holds and that only the worktree points at.
    let detached = daemon.home.worktree_dir(&repo(), &task(2));
    std::fs::remove_dir_all(&detached).unwrap();
    git(dir.path(), &["worktree", "prune"]);
    git(
        dir.path(),
        &["worktree", "add", "-q", "--detach", detached.to_str().unwrap(), "main"],
    );
    agent_runtime::git::identity::capture(&daemon.home, &detached).unwrap();
    std::fs::write(detached.join("review.txt"), "a local-only commit\n").unwrap();
    git(&detached, &["add", "review.txt"]);
    git(&detached, &["commit", "-q", "-m", "local only"]);
    let head = git(&detached, &["rev-parse", "HEAD"]).trim().to_owned();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(!detached.exists());
    let bundle = daemon.home.removed_bundle(&team_id(0));
    let other = tempfile::tempdir().unwrap();
    git(other.path(), &["init", "-q", "-b", "main"]);
    git(
        other.path(),
        &[
            "fetch",
            "-q",
            bundle.to_str().unwrap(),
            &format!("refs/agent-removed/{}:refs/heads/back", task(2)),
        ],
    );
    assert_eq!(git(other.path(), &["rev-parse", "back"]).trim(), head);
}

#[tokio::test]
async fn a_bundle_that_cannot_be_written_leaves_the_team_and_its_files_intact() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let (unmerged, _) = make_team_files(&daemon, dir.path(), &state, 1);
    // A file where the directory of the bundles must be makes the bundle impossible to write.
    std::fs::write(daemon.home.root().join("removed"), "not a directory\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let failure = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap_err();

    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(daemon.state().team(&team_id(0)).is_some());
    assert!(daemon.home.worktree_dir(&repo(), &task(1)).join("work.txt").is_file());
    assert!(daemon.home.task_dir(&task(1)).join("run.log").is_file());
    assert_ne!(git(dir.path(), &["branch", "--list", unmerged.as_str()]).trim(), "");
}

#[tokio::test]
async fn a_worktree_git_cannot_remove_is_kept_and_its_bytes_are_not_counted_as_freed() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let locked = daemon.home.worktree_dir(&repo(), &task(2));
    git(dir.path(), &["worktree", "lock", locked.to_str().unwrap()]);
    let sized = |path: &Path| agent_runtime::disk::directory_size(path).unwrap();
    let expected = sized(&daemon.home.worktree_dir(&repo(), &task(1)))
        + sized(&daemon.home.task_dir(&task(1)))
        + sized(&daemon.home.task_dir(&task(2)));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(removal.freed_bytes, expected);
    assert!(locked.join("README.md").is_file());
    assert!(
        removal.left_behind.iter().any(|left| left.contains(task(2).as_str())),
        "{:?}",
        removal.left_behind
    );
    assert!(daemon.state().team(&team_id(0)).is_none());
}

#[tokio::test]
async fn a_dirty_worktree_git_cannot_remove_is_not_named_as_removed() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let locked = daemon.home.worktree_dir(&repo(), &task(2));
    git(dir.path(), &["worktree", "lock", locked.to_str().unwrap()]);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(
        removal.dirty_worktrees.contains(&abs(&locked)),
        "{:?}",
        removal.dirty_worktrees
    );
    assert!(locked.is_dir());
    assert!(
        removal.left_behind.iter().any(|left| left.contains(task(2).as_str())),
        "{:?}",
        removal.left_behind
    );
}

#[tokio::test]
async fn a_worktree_with_only_untracked_files_is_not_named_as_having_uncommitted_changes() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    // make_team_files changes a tracked file of task 2; this worktree has an untracked file and nothing tracked.
    let second = daemon.home.worktree_dir(&repo(), &task(2));
    git(&second, &["checkout", "-q", "--", "README.md"]);
    std::fs::write(second.join("notes.txt"), "untracked\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(removal.dirty_worktrees.is_empty(), "{:?}", removal.dirty_worktrees);
}

#[tokio::test]
async fn removal_without_surviving_worktrees_refuses_and_preserves_state_and_task_files() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let task_dir = daemon.home.task_dir(&task(1));
    std::fs::create_dir_all(&task_dir).unwrap();
    std::fs::write(task_dir.join("run.log"), "keep me").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let failure = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .expect_err("no repository handle must refuse removal");
    assert_eq!(failure.kind, FailureKind::Refused);
    for number in [1, 2] {
        assert!(failure.message.contains(branch_of(&state, number).as_str()));
    }
    assert!(failure.message.contains("keep one worktree"));
    assert_eq!(std::fs::read_to_string(task_dir.join("run.log")).unwrap(), "keep me");
    assert_eq!(owner.parts.state, state);
    assert_eq!(daemon.state(), state);
    assert!(!daemon.home.removed_bundle(&team_id(0)).exists());
}

#[tokio::test]
async fn failed_removal_state_save_keeps_the_live_team_and_its_files() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    std::fs::remove_file(daemon.home.state_file()).unwrap();
    std::fs::create_dir(daemon.home.state_file()).unwrap();

    let result = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await;

    assert!(matches!(result, Err(super::OwnerError::Store { .. })));
    assert_eq!(owner.parts.state, state);
    assert!(daemon.home.task_dir(&task(1)).join("run.log").is_file());
    assert!(daemon.home.worktree_dir(&repo(), &task(1)).join("work.txt").is_file());
}

#[tokio::test]
async fn removal_reports_persisted_wake_budgets_and_bus_cleanup_limit() {
    use agent_core::state::WakeDelivery;
    use std::num::NonZeroU64;

    let mut state = pair_state();
    state.record_wake_delivery(
        task(1),
        Some(WakeDelivery::Pending {
            message: NonZeroU64::new(91),
            count: 2,
        }),
    );
    state.record_wake_delivery(
        task(2),
        Some(WakeDelivery::Delivered {
            message: None,
            count: 4,
        }),
    );
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removed = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    for (number, message, count, phase) in [(1, "91", 2, "pending"), (2, "unknown", 4, "delivered")] {
        let expected = format!(
            "removed wake budget: task {}, message {message}, count {count}, state {phase}, source {}",
            task(number),
            daemon.home.state_file().display()
        );
        assert!(removed.left_behind.contains(&expected), "{:?}", removed.left_behind);
        assert_eq!(owner.parts.state.wake_delivery(&task(number)), None);
    }
    assert!(
        removed
            .left_behind
            .iter()
            .any(|line| line.contains("bus itself was neither read for wake-ups nor cleaned"))
    );
}

#[tokio::test]
async fn removal_refuses_a_gate_that_outlives_its_agent_run_without_force() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (queue, mut waiting) = crate::daemon::gate::GateQueue::new();
    owner = owner.with_gate(queue);
    let (reply, _answer) = tokio::sync::oneshot::channel();
    owner.gate_request(agent_core::protocol::GateRequest { task: task(1) }, reply);
    let job = waiting.recv().await.unwrap();

    let result = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap();

    assert!(matches!(
        result,
        Err(agent_core::protocol::Failure {
            kind: FailureKind::Conflict,
            ..
        })
    ));
    assert!(!job.cancel.is_cancelled());
    assert_eq!(owner.parts.state, state);
    assert!(daemon.home.task_dir(&task(1)).join("run.log").is_file());
}

#[tokio::test]
async fn forced_removal_waits_for_the_gate_to_finish_before_deleting_files() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (queue, mut waiting) = crate::daemon::gate::GateQueue::new();
    owner = owner.with_gate(queue);
    let (reply, answer) = tokio::sync::oneshot::channel();
    owner.gate_request(agent_core::protocol::GateRequest { task: task(1) }, reply);
    let job = waiting.recv().await.unwrap();
    let mut removal = Box::pin(owner.remove_request(
        &Client::Cli,
        RemoveRequest {
            team: team_id(0),
            force: true,
        },
    ));
    tokio::select! {
        result = &mut removal => panic!("removal completed before cancelling and joining the gate: {result:?}"),
        () = job.cancel.cancelled() => {},
    }
    assert!(daemon.home.task_dir(&task(1)).join("run.log").is_file());
    assert!(daemon.home.worktree_dir(&repo(), &task(1)).join("work.txt").is_file());
    job.reply
        .send(Ok(Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }))
        .unwrap();
    let removed = removal.await.unwrap().unwrap();
    assert_eq!(
        answer.await.unwrap().unwrap(),
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    assert_eq!(removed.stopped, vec![task(1)]);
    assert!(!daemon.home.task_dir(&task(1)).exists());
}

#[tokio::test]
async fn removal_refuses_parked_checks_or_joins_them_before_forced_cleanup() {
    for force in [false, true] {
        let state = pair_state();
        let daemon = Daemon::new(&state, None);
        let dir = checkout();
        make_team_files(&daemon, dir.path(), &state, 1);
        let worktree = daemon.home.worktree_dir(&repo(), &task(1));
        std::fs::create_dir_all(worktree.join(".agent")).unwrap();
        std::fs::write(
            worktree.join(".agent/plan.md"),
            "Finish it.\n\n1. Work\n[x] 1.1 Build\n    Check: /bin/true\n",
        )
        .unwrap();
        let (mut owner, _sinks) = daemon.bare_owner().await;
        let round = agent_core::ids::RoundId::derive(&team_id(0), 1);
        owner
            .parts
            .state
            .team_mut(&team_id(0))
            .unwrap()
            .open_round(round.clone(), None, at(0))
            .unwrap();
        owner
            .parts
            .state
            .begin_run(
                &task(1),
                NewRun {
                    id: "run-20261122-060000-abcd".parse().unwrap(),
                    at: at(0),
                    session: None,
                    rounds: vec![round],
                },
            )
            .unwrap();
        owner
            .parts
            .state
            .find_task_mut(&task(1))
            .unwrap()
            .1
            .transition(TaskStatus::Running)
            .unwrap();
        owner
            .finished(
                &task(1),
                FinishedRun {
                    classified: Classified {
                        end: RunEnd::Reported {
                            outcome: RunOutcome::Done,
                        },
                        pause: None,
                    },
                    finish: RunFinish {
                        exit: ExitStatus::Code(0),
                        stopped_by: StoppedBy::Nobody,
                    },
                    progress: Progress::Made,
                    used_tool: true,
                    session: None,
                    final_message: Some("STATUS: DONE".to_owned()),
                },
            )
            .await
            .unwrap();
        assert!(owner.parked.contains_key(&task(1)));
        let result = owner
            .remove_request(
                &Client::Cli,
                RemoveRequest {
                    team: team_id(0),
                    force,
                },
            )
            .await
            .unwrap();
        if force {
            assert_eq!(result.unwrap().stopped, vec![task(1)]);
            assert!(owner.parked.is_empty());
            assert!(
                owner.checks.is_empty(),
                "check tasks must be joined before their files go"
            );
            assert!(!worktree.exists());
        } else {
            assert!(matches!(
                result,
                Err(agent_core::protocol::Failure {
                    kind: FailureKind::Conflict,
                    ..
                })
            ));
            assert!(worktree.is_dir());
            owner.halt_parked_check(&task(1)).await.unwrap();
            while let Some(joined) = owner.checks.join_next_with_id().await {
                owner.check_batch_done(joined).await.unwrap();
            }
        }
    }
}

#[tokio::test]
async fn removal_joins_pending_disk_cleanup_before_measuring_and_deleting() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let job = owner.disk_jobs.spawn(async {
        super::super::disk::DiskJob::Target {
            task: task(1),
            outcome: super::super::disk::BuildDirOutcome::Released { bytes: 0 },
        }
    });
    owner.pending_removals.start(job.id(), &task(1));
    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert!(!owner.pending_removals.contains(&task(1)));
    assert!(owner.disk_jobs.is_empty());
}

#[tokio::test]
async fn removal_refuses_corrupt_git_metadata_without_deleting_state_or_files() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    let (branch, _) = make_team_files(&daemon, checkout.path(), &state, 1);
    let tip = git(checkout.path(), &["rev-parse", branch.as_str()]);
    for number in [1, 2] {
        let path = daemon.home.worktree_dir(&repo(), &task(number));
        std::fs::write(path.join(".git"), "invalid git metadata\n").unwrap();
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let result = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap();

    assert_eq!(result.unwrap_err().kind, FailureKind::Internal);
    assert!(owner.parts.state.team(&team_id(0)).is_some());
    for number in [1, 2] {
        assert!(daemon.home.task_dir(&task(number)).exists());
        assert!(daemon.home.worktree_dir(&repo(), &task(number)).exists());
    }
    assert_eq!(git(checkout.path(), &["rev-parse", branch.as_str()]), tip);
}

#[tokio::test]
async fn removal_discards_task_caches_and_preserves_the_other_teams_entries() {
    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    make_team_files(&daemon, checkout.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    for number in 1..=4 {
        owner.task_plans.insert(task(number), Vec::new());
        owner
            .deferred_targets
            .insert(task(number), daemon.home.task_dir(&task(number)).join("target"));
    }

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    let retained = BTreeSet::from([task(3), task(4)]);
    assert_eq!(owner.task_plans.keys().cloned().collect::<BTreeSet<_>>(), retained);
    assert_eq!(
        owner.deferred_targets.keys().cloned().collect::<BTreeSet<_>>(),
        retained
    );
}

#[tokio::test]
async fn removal_drops_what_was_told_about_the_unreadable_plans_of_its_tasks_only() {
    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    make_team_files(&daemon, checkout.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let digest = PlanTextDigest::of("a plan that does not read");
    owner
        .checkpoints
        .plan_told
        .seed(&[task(1), task(2), task(3), task(4)], digest);

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        owner.checkpoints.plan_told.recorded_tasks(),
        BTreeSet::from([task(3), task(4)])
    );
}

#[tokio::test]
async fn mixed_git_and_plain_worktrees_are_removed() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let branch = branch_of(&state, 1);
    let git_tree = daemon.home.worktree_dir(&repo(), &task(1));
    let plain_tree = daemon.home.worktree_dir(&repo(), &task(2));
    std::fs::create_dir_all(git_tree.parent().unwrap()).unwrap();
    worktree(&daemon.home, dir.path(), &git_tree, &branch);
    std::fs::create_dir_all(&plain_tree).unwrap();
    std::fs::write(plain_tree.join("drawing.svg"), "<svg/>\n").unwrap();
    for number in [1, 2] {
        std::fs::create_dir_all(daemon.home.task_dir(&task(number))).unwrap();
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let result = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap();

    assert_eq!(result.map(|removal| removal.tasks), Ok(vec![task(1), task(2)]));
    for number in [1, 2] {
        assert!(!daemon.home.worktree_dir(&repo(), &task(number)).exists());
        assert!(!daemon.home.task_dir(&task(number)).exists());
    }
    assert_eq!(git(dir.path(), &["branch", "--list", branch.as_str()]).trim(), "");
    assert!(daemon.state().team(&team_id(0)).is_none());
}

#[tokio::test]
async fn removal_joins_previously_halted_checks_before_cleanup() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let worktree = daemon.home.worktree_dir(&repo(), &task(1));
    std::fs::create_dir_all(worktree.join(".agent")).unwrap();
    std::fs::write(
        worktree.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Build\n    Check: /bin/true\n",
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let round = agent_core::ids::RoundId::derive(&team_id(0), 1);
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round.clone(), None, at(0))
        .unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: "run-20261122-060000-abcd".parse().unwrap(),
                at: at(0),
                session: None,
                rounds: vec![round],
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await
        .unwrap();
    assert!(owner.parked.contains_key(&task(1)));
    owner.halt_parked_check(&task(1)).await.unwrap();
    assert_eq!(owner.aborted_checks.len(), 1);
    let removed = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        owner.checks.len(),
        0,
        "halted checks must be joined before their files go"
    );
    assert_eq!(owner.aborted_checks.len(), 0);
    assert_eq!(removed.stopped, Vec::<agent_core::ids::TaskId>::new());
    assert!(!worktree.exists());
    assert!(!daemon.home.task_dir(&task(1)).exists());
    assert!(daemon.state().team(&team_id(0)).is_none());
}

#[tokio::test]
async fn plain_only_worktrees_are_removed_and_their_bytes_are_counted() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let mut expected_bytes = 0;
    for number in [1, 2] {
        let worktree = daemon.home.worktree_dir(&repo(), &task(number));
        let task_dir = daemon.home.task_dir(&task(number));
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(worktree.join("drawing.svg"), "<svg/>\n").unwrap();
        std::fs::write(task_dir.join("run.log"), "finished\n").unwrap();
        expected_bytes += super::size_of(worktree).await.unwrap();
        expected_bytes += super::size_of(task_dir).await.unwrap();
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    for number in [1, 2] {
        assert!(
            !daemon.home.worktree_dir(&repo(), &task(number)).exists(),
            "plain worktree {number} was left behind"
        );
        assert!(!daemon.home.task_dir(&task(number)).exists());
    }
    assert_eq!(removal.freed_bytes, expected_bytes);
    assert_eq!(removal.tasks, vec![task(1), task(2)]);
    assert_eq!(removal.bundle, None);
    assert_eq!(removal.branches, Vec::<BranchName>::new());
    assert!(daemon.state().team(&team_id(0)).is_none());
}

#[tokio::test]
async fn removal_drops_what_was_told_about_the_split_of_its_solo_tasks_only() {
    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    make_team_files(&daemon, checkout.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let item: agent_core::ids::ItemId = "1.1".parse().unwrap();
    for number in 1..=4 {
        assert!(owner.solo_splits.note(&task(number), item));
    }

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    let told: Vec<bool> = (1..=4)
        .map(|number| owner.solo_splits.is_told(&task(number), item))
        .collect();
    assert_eq!(told, vec![false, false, true, true]);
}

/// Takes the worktrees of tasks `first` and `first + 1` away as the cleanup after a merge does, keeping their branches.
fn drop_worktrees(daemon: &Daemon, checkout: &Path, first: u32) {
    for number in [first, first + 1] {
        let dir = daemon.home.worktree_dir(&repo(), &task(number));
        git(checkout, &["worktree", "remove", "--force", dir.to_str().unwrap()]);
    }
}

#[tokio::test]
async fn a_team_without_worktrees_is_removed_through_another_worktree_of_its_repository() {
    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let (unmerged, merged) = make_team_files(&daemon, dir.path(), &state, 1);
    make_team_files(&daemon, dir.path(), &state, 3);
    let tip = git(dir.path(), &["rev-parse", unmerged.as_str()]).trim().to_owned();
    drop_worktrees(&daemon, dir.path(), 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .expect("a worktree of another team reaches the branches");

    assert_eq!(removal.bundled, vec![unmerged.clone()]);
    let bundle = daemon.home.removed_bundle(&team_id(0));
    let heads = git(dir.path(), &["bundle", "list-heads", bundle.to_str().unwrap()]);
    assert!(heads.contains(&format!("{tip} refs/heads/{unmerged}")), "{heads}");
    assert_eq!(git(dir.path(), &["branch", "--list", unmerged.as_str()]).trim(), "");
    assert_eq!(git(dir.path(), &["branch", "--list", merged.as_str()]).trim(), "");
    for number in [1, 2] {
        assert!(!daemon.home.task_dir(&task(number)).exists());
    }
    assert!(daemon.home.worktree_dir(&repo(), &task(3)).join("work.txt").is_file());
    assert!(daemon.state().team(&team_id(0)).is_none());
    assert!(daemon.state().team(&team_id(1)).is_some());
}

#[tokio::test]
async fn a_team_without_worktrees_or_branches_is_removed_without_a_bundle() {
    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let (unmerged, merged) = make_team_files(&daemon, dir.path(), &state, 1);
    make_team_files(&daemon, dir.path(), &state, 3);
    drop_worktrees(&daemon, dir.path(), 1);
    git(dir.path(), &["branch", "-D", unmerged.as_str(), merged.as_str()]);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .expect("branches that are gone need no worktree");

    assert_eq!(removal.bundle, None);
    assert_eq!(removal.bundled, Vec::<BranchName>::new());
    assert!(!daemon.home.removed_bundle(&team_id(0)).exists());
    for number in [1, 2] {
        assert!(!daemon.home.task_dir(&task(number)).exists());
    }
    assert!(daemon.state().team(&team_id(0)).is_none());
    assert!(daemon.state().team(&team_id(1)).is_some());
}

#[tokio::test]
async fn removal_forgets_the_done_exemption_of_its_tasks_only() {
    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    make_team_files(&daemon, checkout.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    for number in 1..=4 {
        owner.done_exempt.insert(task(number));
    }

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        owner.done_exempt.iter().cloned().collect::<BTreeSet<_>>(),
        BTreeSet::from([task(3), task(4)])
    );
}

// Finding 10 of PR #587: a removed team leaves no explicit resume of its tasks and no logged same-tip pair behind.
#[tokio::test]
async fn forgetting_a_team_drops_its_explicit_resumes_and_logged_tips() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let tip: agent_core::state::CommitId = "a".repeat(40).parse().unwrap();
    owner.explicit_resumes.extend([task(1), task(5)]);
    owner
        .logged_tip_folds
        .extend([(team_id(0), tip.clone()), (team_id(1), tip.clone())]);

    owner.forget_team(&team_id(0), &[task(1), task(2)]);

    assert_eq!(owner.explicit_resumes, std::collections::HashSet::from([task(5)]));
    assert_eq!(
        owner.logged_tip_folds,
        std::collections::HashSet::from([(team_id(1), tip)])
    );
}

#[tokio::test]
async fn forgetting_a_team_discards_its_stop_causes_only() {
    use agent_core::state::StopCause;

    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.stop_causes.extend([
        (task(1), StopCause::Swap),
        (task(2), StopCause::Human),
        (task(5), StopCause::RoundOverdue),
    ]);

    owner.forget_team(&team_id(0), &[task(1), task(2)]);

    assert_eq!(
        owner.stop_causes,
        std::collections::HashMap::from([(task(5), StopCause::RoundOverdue)])
    );
}

#[tokio::test]
async fn removal_drops_the_gate_spans_of_its_tasks_only() {
    use agent_core::decide::round_limit::HumanWait;

    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    make_team_files(&daemon, checkout.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    for number in 1..=4 {
        owner.shift_tracking.gate_spans.insert(
            task(number),
            vec![HumanWait {
                asked_at: at(60),
                answered_at: Some(at(120)),
            }],
        );
    }

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        owner.shift_tracking.gate_spans.keys().cloned().collect::<BTreeSet<_>>(),
        BTreeSet::from([task(3), task(4)])
    );
}

#[tokio::test]
async fn removal_deletes_protected_records_even_without_a_task_directory() {
    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    make_team_files(&daemon, checkout.path(), &state, 1);
    make_team_files(&daemon, checkout.path(), &state, 3);
    for number in [1, 2, 3] {
        let records = daemon.home.records_dir(&task(number));
        std::fs::create_dir_all(&records).unwrap();
        std::fs::write(records.join("gate.json"), "{}").unwrap();
    }
    std::fs::remove_dir_all(daemon.home.task_dir(&task(2))).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(removal.tasks, vec![task(1), task(2)]);
    for number in [1, 2] {
        assert!(!daemon.home.records_dir(&task(number)).exists());
    }
    assert!(daemon.home.records_dir(&task(3)).join("gate.json").is_file());
}

#[tokio::test]
async fn removing_a_team_removes_read_only_go_cache_without_following_cache_links() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    make_team_files(&daemon, checkout.path(), &state, 1);
    let module = daemon
        .home
        .task_dir(&task(1))
        .join("cache/go/pkg/mod/example.com/module@v1");
    std::fs::create_dir_all(&module).expect("module cache");
    std::fs::write(module.join("go.mod"), "module example.com/module\n").expect("module");
    std::fs::set_permissions(&module, std::fs::Permissions::from_mode(0o555)).expect("read-only cache");
    let external = tempfile::tempdir().expect("external cache");
    std::fs::write(external.path().join("keep"), "untouched").expect("external file");
    std::fs::set_permissions(external.path(), std::fs::Permissions::from_mode(0o555)).expect("read-only external");
    symlink(external.path(), module.parent().expect("cache parent").join("alias")).expect("cache link");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .expect("removal request")
        .expect("idle team");

    let external_mode = std::fs::metadata(external.path())
        .expect("external metadata")
        .permissions()
        .mode()
        & 0o777;
    std::fs::set_permissions(external.path(), std::fs::Permissions::from_mode(0o755)).expect("external cleanup");
    if module.try_exists().expect("remaining cache") {
        std::fs::set_permissions(&module, std::fs::Permissions::from_mode(0o755)).expect("cache cleanup");
    }
    assert!(!daemon.home.task_dir(&task(1)).exists());
    assert!(!daemon.home.task_dir(&task(2)).exists());
    assert_eq!(external_mode, 0o555);
    assert_eq!(
        std::fs::read_to_string(external.path().join("keep")).expect("external file remains"),
        "untouched"
    );
}

#[tokio::test]
async fn forgetting_a_team_discards_its_conflict_base_snapshots_only() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let tip: agent_core::state::CommitId = "a".repeat(40).parse().unwrap();
    let number = crate::fixtures::pr(1).number;
    owner
        .watch
        .conflict_bases
        .extend([((team_id(0), number), tip.clone()), ((team_id(1), number), tip.clone())]);

    owner.forget_team(&team_id(0), &[task(1), task(2)]);

    assert_eq!(
        owner.watch.conflict_bases,
        std::collections::HashMap::from([((team_id(1), number), tip)])
    );
}

#[tokio::test]
async fn removing_a_team_deletes_the_check_build_directories_of_its_tasks() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    let warm = daemon.home.check_build_dir(&task(1));
    let locked = warm.join("target/locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("file"), "built").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(!warm.exists(), "the check build directory of the task stays");
    assert!(removal.freed_bytes > 0);
    assert!(
        !removal
            .left_behind
            .iter()
            .any(|left| left.contains("check build directory")),
        "{:?}",
        removal.left_behind
    );
}

use std::os::unix::fs::PermissionsExt as _;

#[tokio::test]
async fn removing_a_team_takes_away_the_ended_marker_of_a_task_without_a_build() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    let warm = daemon.home.check_build_dir(&task(1));
    // The task ended before any check built anything: the ended marker is all that is left of it.
    agent_runtime::verification::retire_retained(warm.clone())
        .await
        .unwrap();
    let marker = warm.with_file_name(format!("{}.ended", task(1).as_str()));
    assert!(marker.is_file(), "the ended marker is written");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(!marker.exists(), "the ended marker of a removed task stays");
    assert!(
        !removal
            .left_behind
            .iter()
            .any(|left| left.contains("check build directory")),
        "{:?}",
        removal.left_behind
    );
}

#[tokio::test]
async fn a_removal_that_cannot_measure_a_directory_refuses_and_keeps_the_team() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let (unmerged, _) = make_team_files(&daemon, dir.path(), &state, 1);
    // A regular file where a check build directory must be makes the measure of that directory fail.
    let build = daemon.home.check_build_dir(&task(1));
    std::fs::create_dir_all(build.parent().unwrap()).unwrap();
    std::fs::write(&build, "not a directory\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let failure = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap_err();

    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(daemon.state().team(&team_id(0)).is_some(), "the refusal keeps the team");
    assert!(
        daemon.home.worktree_dir(&repo(), &task(1)).join("work.txt").is_file(),
        "the refusal touches no worktree"
    );
    assert!(daemon.home.task_dir(&task(1)).join("run.log").is_file());
    assert_ne!(git(dir.path(), &["branch", "--list", unmerged.as_str()]).trim(), "");
}

#[tokio::test]
async fn a_directory_that_cannot_be_measured_is_named_and_counted_as_none() {
    let dir = tempfile::tempdir().unwrap();
    // A regular file where a directory must be: reading its entries fails, so the walk cannot measure it.
    let file = dir.path().join("not-a-directory");
    std::fs::write(&file, "text\n").unwrap();
    let mut removal = super::Removal {
        team: team_id(0),
        stopped: Vec::new(),
        tasks: Vec::new(),
        bundle: None,
        bundled: Vec::new(),
        branches: Vec::new(),
        closed_pull_requests: Vec::new(),
        dirty_worktrees: Vec::new(),
        freed_bytes: 0,
        left_behind: Vec::new(),
    };

    let bytes = super::measure_before_delete(&mut removal, "task directory of a task", &file).await;

    assert_eq!(bytes, 0, "a directory that cannot be measured counts as none");
    assert_eq!(removal.left_behind.len(), 1, "{:?}", removal.left_behind);
    assert!(
        removal.left_behind[0].contains("not measured:"),
        "the failure names the measure: {:?}",
        removal.left_behind
    );
}

/// Writes `runs` — each `(team, task, role, run_number)` — into the history of `daemon`.
fn record_history_runs(
    daemon: &Daemon,
    worktree: &Path,
    runs: &[(
        &agent_core::ids::TeamId,
        &agent_core::ids::TaskId,
        agent_core::kinds::Role,
        u32,
    )],
) {
    use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
    use agent_core::ids::RunId;
    use agent_core::kinds::{CliKind, Tier};
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};

    let db = HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: std::sync::Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    for (team, task_id, role, number) in runs {
        let run = RunId::from_str(&format!("run-20261219-062902-{number:04}")).unwrap();
        started.history.record(Record::Run(Box::new(RunStart {
            run,
            team: (*team).clone(),
            task: (*task_id).clone(),
            at: at(*number),
            agent: AgentIdentity {
                name: "worker-1".to_owned(),
                tier: Tier::Worker,
                cli: CliKind::Claude,
                model: None,
            },
            role: *role,
            rounds: Vec::new(),
            why: RunWhy::FirstRun,
            prompt: "Do the step.".to_owned(),
            worktree: abs(worktree),
            branch: BranchName::from_str("main").unwrap(),
            session: None,
        })));
    }
    started.history.flush();
    started.writer.close().unwrap();
}

#[tokio::test]
async fn worker_tasks_of_returns_distinct_worker_tasks_of_the_team_only() {
    use agent_core::kinds::Role;

    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let team0 = team_id(0);
    let team1 = team_id(1);
    let worker_a = task(20);
    let worker_b = task(21);
    let member_task = task(1);
    let investigator_task = task(22);
    let other_worker = task(23);
    record_history_runs(
        &daemon,
        dir.path(),
        &[
            (&team0, &worker_a, Role::Worker, 1),
            (&team0, &worker_a, Role::Worker, 2),
            (&team0, &member_task, Role::Member, 3),
            (&team0, &investigator_task, Role::Investigator, 4),
            (&team1, &other_worker, Role::Worker, 5),
            (&team0, &worker_b, Role::Worker, 6),
        ],
    );
    let (owner, _sinks) = daemon.bare_owner().await;

    let found = owner.worker_tasks_of(&team0).await.unwrap();

    assert_eq!(found, vec![worker_a, worker_b]);
}

#[tokio::test]
async fn a_removal_deletes_the_task_directories_of_the_teams_workers() {
    use agent_core::kinds::Role;

    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    let team0 = team_id(0);
    let worker_task = task(20);
    record_history_runs(
        &daemon,
        dir.path(),
        &[
            (&team0, &worker_task, Role::Worker, 1),
            (&team0, &worker_task, Role::Worker, 2),
        ],
    );
    let worker_task_dir = daemon.home.task_dir(&worker_task);
    let worker_records_dir = daemon.home.records_dir(&worker_task);
    let worker_check_build = daemon.home.check_build_dir(&worker_task);
    let worker_worktree = daemon.home.worktree_dir(&repo(), &worker_task);
    std::fs::create_dir_all(&worker_task_dir).unwrap();
    std::fs::write(worker_task_dir.join("run.log"), "worker run log\n").unwrap();
    std::fs::create_dir_all(&worker_records_dir).unwrap();
    std::fs::write(worker_records_dir.join("record.json"), "{\"ok\":true}\n").unwrap();
    std::fs::create_dir_all(&worker_check_build).unwrap();
    std::fs::write(worker_check_build.join("artifact.bin"), "build output\n").unwrap();
    std::fs::create_dir_all(&worker_worktree).unwrap();
    std::fs::write(worker_worktree.join("keep.txt"), "worker worktree stays\n").unwrap();

    let sized = |path: &Path| agent_runtime::disk::directory_size(path).unwrap();
    let expected_bytes = sized(&daemon.home.worktree_dir(&repo(), &task(1)))
        + sized(&daemon.home.worktree_dir(&repo(), &task(2)))
        + sized(&daemon.home.task_dir(&task(1)))
        + sized(&daemon.home.task_dir(&task(2)))
        + sized(&worker_task_dir)
        + sized(&worker_records_dir)
        + sized(&worker_check_build);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team0,
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(!worker_task_dir.exists(), "tasks/W must be deleted");
    assert!(!worker_records_dir.exists(), "records/W must be deleted");
    assert!(!worker_check_build.exists(), "check_build_dir of W must be deleted");
    assert!(
        worker_worktree.join("keep.txt").is_file(),
        "no worktree is collected for a pool worker"
    );
    assert_eq!(removal.freed_bytes, expected_bytes);
    assert!(
        !removal
            .left_behind
            .iter()
            .any(|line| line.contains("the team's workers")),
        "{:?}",
        removal.left_behind
    );
}

#[tokio::test]
async fn a_removal_keeps_the_task_directory_of_another_teams_worker() {
    use agent_core::kinds::Role;

    let state = two_teams();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    let team0 = team_id(0);
    let team1 = team_id(1);
    let own_worker = task(20);
    let other_worker = task(22);
    record_history_runs(
        &daemon,
        dir.path(),
        &[
            (&team0, &own_worker, Role::Worker, 1),
            (&team1, &other_worker, Role::Worker, 2),
        ],
    );
    let own_task_dir = daemon.home.task_dir(&own_worker);
    let other_task_dir = daemon.home.task_dir(&other_worker);
    let other_records_dir = daemon.home.records_dir(&other_worker);
    std::fs::create_dir_all(&own_task_dir).unwrap();
    std::fs::write(own_task_dir.join("run.log"), "own worker\n").unwrap();
    std::fs::create_dir_all(&other_task_dir).unwrap();
    std::fs::write(other_task_dir.join("run.log"), "other team worker\n").unwrap();
    std::fs::create_dir_all(&other_records_dir).unwrap();
    std::fs::write(other_records_dir.join("record.json"), "{}\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team0,
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(!own_task_dir.exists(), "own team worker directory must be deleted");
    assert!(
        other_task_dir.join("run.log").is_file(),
        "another team's worker task directory must stay"
    );
    assert!(
        other_records_dir.join("record.json").is_file(),
        "another team's worker records directory must stay"
    );
    assert!(
        !removal
            .left_behind
            .iter()
            .any(|line| line.contains("the team's workers")),
        "{:?}",
        removal.left_behind
    );
}

#[tokio::test]
async fn an_unreadable_history_keeps_the_workers_directories_and_says_so() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    std::fs::write(daemon.home.history_file(), b"not a sqlite database\n").unwrap();
    let worker_task = task(20);
    let worker_task_dir = daemon.home.task_dir(&worker_task);
    std::fs::create_dir_all(&worker_task_dir).unwrap();
    std::fs::write(worker_task_dir.join("run.log"), "worker run\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(daemon.state().team(&team_id(0)).is_none(), "removal must succeed");
    assert!(
        worker_task_dir.join("run.log").is_file(),
        "worker directory stays when history cannot be read"
    );
    assert!(
        removal.left_behind.iter().any(|line| {
            line.starts_with("the task directories of the team's workers are kept: the history cannot be read: ")
        }),
        "expected history-read note in left_behind, got: {:?}",
        removal.left_behind
    );
}

#[tokio::test]
async fn a_removal_counts_a_roster_task_in_worker_history_only_once() {
    use agent_core::kinds::Role;

    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    let team0 = team_id(0);
    let roster_task = task(1);
    record_history_runs(&daemon, dir.path(), &[(&team0, &roster_task, Role::Worker, 1)]);
    let roster_records_dir = daemon.home.records_dir(&roster_task);
    std::fs::create_dir_all(&roster_records_dir).unwrap();
    std::fs::write(roster_records_dir.join("record.json"), "{\"roster\":true}\n").unwrap();

    let sized = |path: &Path| agent_runtime::disk::directory_size(path).unwrap();
    let expected_bytes = sized(&daemon.home.worktree_dir(&repo(), &task(1)))
        + sized(&daemon.home.worktree_dir(&repo(), &task(2)))
        + sized(&daemon.home.task_dir(&task(1)))
        + sized(&daemon.home.task_dir(&task(2)))
        + sized(&roster_records_dir);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team0,
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(!daemon.home.task_dir(&roster_task).exists());
    assert!(!roster_records_dir.exists());
    assert_eq!(removal.freed_bytes, expected_bytes);
    assert!(
        !removal
            .left_behind
            .iter()
            .any(|line| line.contains("task directory of")),
        "{:?}",
        removal.left_behind
    );
}

#[tokio::test]
async fn a_removal_skips_missing_worker_directories_without_leaving_an_error() {
    use agent_core::kinds::Role;

    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    let team0 = team_id(0);
    let only_task_worker = task(20);
    let only_records_worker = task(21);
    record_history_runs(
        &daemon,
        dir.path(),
        &[
            (&team0, &only_task_worker, Role::Worker, 1),
            (&team0, &only_records_worker, Role::Worker, 2),
        ],
    );
    let only_task_dir = daemon.home.task_dir(&only_task_worker);
    let only_records_dir = daemon.home.records_dir(&only_records_worker);
    std::fs::create_dir_all(&only_task_dir).unwrap();
    std::fs::write(only_task_dir.join("run.log"), "only task dir\n").unwrap();
    std::fs::create_dir_all(&only_records_dir).unwrap();
    std::fs::write(only_records_dir.join("record.json"), "{\"only_records\":true}\n").unwrap();

    let sized = |path: &Path| agent_runtime::disk::directory_size(path).unwrap();
    let expected_bytes = sized(&daemon.home.worktree_dir(&repo(), &task(1)))
        + sized(&daemon.home.worktree_dir(&repo(), &task(2)))
        + sized(&daemon.home.task_dir(&task(1)))
        + sized(&daemon.home.task_dir(&task(2)))
        + sized(&only_task_dir)
        + sized(&only_records_dir);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team0,
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(!only_task_dir.exists());
    assert!(!only_records_dir.exists());
    assert_eq!(removal.freed_bytes, expected_bytes);
    assert!(
        !removal.left_behind.iter().any(|line| {
            line.contains("task directory of")
                || line.contains(only_task_worker.as_str())
                || line.contains(only_records_worker.as_str())
        }),
        "{:?}",
        removal.left_behind
    );
}

#[tokio::test]
async fn a_removal_refuses_an_in_flight_pool_worker_without_force() {
    use agent_core::kinds::Role;

    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    let team0 = team_id(0);
    let worker_task = task(20);
    record_history_runs(&daemon, dir.path(), &[(&team0, &worker_task, Role::Worker, 1)]);
    let worker_task_dir = daemon.home.task_dir(&worker_task);
    let worker_records_dir = daemon.home.records_dir(&worker_task);
    std::fs::create_dir_all(&worker_task_dir).unwrap();
    std::fs::write(worker_task_dir.join("run.log"), "in-flight worker\n").unwrap();
    std::fs::create_dir_all(&worker_records_dir).unwrap();
    std::fs::write(worker_records_dir.join("record.json"), "{\"active\":true}\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.in_flight.insert(worker_task.clone());
    owner.pool_dispatch.run_teams.insert(worker_task.clone(), team0.clone());

    let failure = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team0.clone(),
                force: false,
            },
        )
        .await
        .unwrap()
        .expect_err("non-forced removal must refuse an in-flight pool worker");

    assert_eq!(failure.kind, FailureKind::Conflict);
    assert!(daemon.state().team(&team0).is_some(), "the team must remain in state");
    assert!(
        worker_task_dir.join("run.log").is_file(),
        "the in-flight worker's task directory must be preserved"
    );
    assert!(
        worker_records_dir.join("record.json").is_file(),
        "the in-flight worker's records directory must be preserved"
    );
}

#[tokio::test]
async fn forced_removal_stops_and_joins_an_in_flight_pool_worker_before_deleting_its_files() {
    use agent_core::kinds::Role;
    use agent_runtime::run::RunVerdict;
    use tokio_util::sync::CancellationToken;

    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    let team0 = team_id(0);
    let worker_task = task(20);
    record_history_runs(&daemon, dir.path(), &[(&team0, &worker_task, Role::Worker, 1)]);
    let worker_task_dir = daemon.home.task_dir(&worker_task);
    let worker_records_dir = daemon.home.records_dir(&worker_task);
    std::fs::create_dir_all(&worker_task_dir).unwrap();
    std::fs::write(worker_task_dir.join("run.log"), "in-flight worker\n").unwrap();
    std::fs::create_dir_all(&worker_records_dir).unwrap();
    std::fs::write(worker_records_dir.join("record.json"), "{\"active\":true}\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let cancel = CancellationToken::new();
    let wait_cancel = cancel.clone();
    let handle = owner.runs.spawn(async move {
        wait_cancel.cancelled().await;
        Ok(RunVerdict::Interrupted { session: None })
    });
    owner.running.insert(handle.id(), worker_task.clone());
    owner.in_flight.insert(worker_task.clone());
    owner.cancels.insert(worker_task.clone(), cancel.clone());
    owner.pool_dispatch.run_teams.insert(worker_task.clone(), team0.clone());

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team0.clone(),
                force: true,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(cancel.is_cancelled(), "forced removal must cancel the pool worker");
    assert_eq!(removal.stopped, vec![worker_task.clone()]);
    assert!(!owner.in_flight.contains(&worker_task));
    assert!(!worker_task_dir.exists());
    assert!(!worker_records_dir.exists());
    assert!(daemon.state().team(&team0).is_none());
}

#[tokio::test]
async fn a_removal_refuses_a_pool_worker_known_only_through_serving() {
    use std::num::NonZeroU64;

    use agent_core::kinds::Role;
    use agent_runtime::agentbus::RequestId;

    use super::super::teams::Served;

    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let _files = make_team_files(&daemon, dir.path(), &state, 1);
    let team0 = team_id(0);
    let worker_task = task(20);
    record_history_runs(&daemon, dir.path(), &[(&team0, &worker_task, Role::Worker, 1)]);
    let worker_task_dir = daemon.home.task_dir(&worker_task);
    let worker_records_dir = daemon.home.records_dir(&worker_task);
    std::fs::create_dir_all(&worker_task_dir).unwrap();
    std::fs::write(worker_task_dir.join("run.log"), "serving worker\n").unwrap();
    std::fs::create_dir_all(&worker_records_dir).unwrap();
    std::fs::write(worker_records_dir.join("record.json"), "{\"serving\":true}\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    assert!(owner.pool_dispatch.run_teams.is_empty());
    owner.in_flight.insert(worker_task.clone());
    owner.serving.insert(
        worker_task.clone(),
        Served {
            request: RequestId::new(NonZeroU64::new(1).unwrap()),
            requester: "claude-1".parse().unwrap(),
            requester_task: task(1),
            worker: "worker-1".parse().unwrap(),
            started: at(1),
            base: None,
        },
    );

    let failure = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team0.clone(),
                force: false,
            },
        )
        .await
        .unwrap()
        .expect_err("non-forced removal must refuse a pool worker known only through serving");

    assert_eq!(failure.kind, FailureKind::Conflict);
    assert!(daemon.state().team(&team0).is_some(), "the team must remain in state");
    assert!(
        worker_task_dir.join("run.log").is_file(),
        "the serving worker's task directory must be preserved"
    );
    assert!(
        worker_records_dir.join("record.json").is_file(),
        "the serving worker's records directory must be preserved"
    );
}

#[tokio::test]
async fn a_team_is_removed_through_the_saved_checkout_when_its_repository_has_no_worktree_left() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let (unmerged, merged) = make_team_files(&daemon, dir.path(), &state, 1);
    let tip = git(dir.path(), &["rev-parse", unmerged.as_str()]).trim().to_owned();
    drop_worktrees(&daemon, dir.path(), 1);
    let saved = daemon.home.snapshot_checkout_file(&repo());
    std::fs::create_dir_all(saved.parent().unwrap()).unwrap();
    std::fs::write(&saved, format!("{}\n", dir.path().display())).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .expect("the saved checkout of the repository reaches the branches");

    assert_eq!(removal.bundled, vec![unmerged.clone()]);
    let bundle = daemon.home.removed_bundle(&team_id(0));
    let heads = git(dir.path(), &["bundle", "list-heads", bundle.to_str().unwrap()]);
    assert!(heads.contains(&format!("{tip} refs/heads/{unmerged}")), "{heads}");
    assert_eq!(git(dir.path(), &["branch", "--list", unmerged.as_str()]).trim(), "");
    assert_eq!(git(dir.path(), &["branch", "--list", merged.as_str()]).trim(), "");
    for number in [1, 2] {
        assert!(!daemon.home.task_dir(&task(number)).exists());
    }
    assert!(daemon.state().team(&team_id(0)).is_none());
}

#[tokio::test]
async fn a_team_without_any_worktree_or_saved_checkout_of_its_repository_is_still_refused() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let (unmerged, _merged) = make_team_files(&daemon, dir.path(), &state, 1);
    drop_worktrees(&daemon, dir.path(), 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let refusal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .expect_err("nothing reaches the branches");

    assert_eq!(refusal.kind, FailureKind::Refused);
    assert!(refusal.message.contains("no worktree survives"), "{}", refusal.message);
    assert_ne!(git(dir.path(), &["branch", "--list", unmerged.as_str()]).trim(), "");
    assert!(daemon.state().team(&team_id(0)).is_some());
}

#[tokio::test]
async fn removing_a_team_removes_resource_base_rules_files() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = checkout();
    let (_unmerged, _merged) = make_team_files(&daemon, dir.path(), &state, 1);
    for number in [1, 2] {
        let base = daemon.home.resource_base_rules_file(&task(number));
        std::fs::create_dir_all(base.parent().expect("resources dir")).unwrap();
        std::fs::write(&base, "{}").unwrap();
        assert!(base.exists());
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .expect("removal succeeds");

    for number in [1, 2] {
        assert!(
            !daemon.home.resource_base_rules_file(&task(number)).exists(),
            "resource base rules for task {number} must be removed with the team"
        );
    }
}

/// A one-item team whose item and completed round carry `receipt`, or unknown legacy evidence when it is `None`.
fn squash_merged_state(receipt: Option<(&str, &str)>) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![Member::new(task(2), normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("1. Squash work\n[ ] 1.1 The item\n    Do it.\n".to_owned()).unwrap(),
        crew,
    );
    let item: ItemId = "1.1".parse().unwrap();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    let branch: BranchName = "agents/claude-1/item-1-1".parse().unwrap();
    let pr = PullRequest {
        number: PrNumber::new(std::num::NonZeroU32::new(1).unwrap()),
        branch: branch.clone(),
        opened_at: at(10),
    };
    team.open_round(round.clone(), Some(item), at(1)).unwrap();
    {
        let mut handle = team.item_mut(item).unwrap();
        handle
            .advance(ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch,
            })
            .unwrap();
        handle
            .advance(ItemPhase::InReview {
                pr: pr.clone(),
                reviews: Vec::new(),
            })
            .unwrap();
        handle.complete_merged_by_human(&pr, at(20)).unwrap();
        if let Some((head, commit)) = receipt {
            handle
                .record_merge(&head.parse().unwrap(), Some(&commit.parse().unwrap()))
                .unwrap();
        }
    }
    team.close_round(&round, at(21), RoundEnd::Merged).unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// Creates both team worktrees from `main` and their task directories.
fn team_worktrees(
    daemon: &Daemon,
    checkout: &Path,
    state: &State,
) -> (BranchName, BranchName, std::path::PathBuf, std::path::PathBuf) {
    let first_branch = branch_of(state, 1);
    let second_branch = branch_of(state, 2);
    let first_dir = daemon.home.worktree_dir(&repo(), &task(1));
    let second_dir = daemon.home.worktree_dir(&repo(), &task(2));
    std::fs::create_dir_all(first_dir.parent().unwrap()).unwrap();
    worktree(&daemon.home, checkout, &first_dir, &first_branch);
    worktree(&daemon.home, checkout, &second_dir, &second_branch);
    for number in [1, 2] {
        let dir = daemon.home.task_dir(&task(number));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("run.log"), "a run\n").unwrap();
    }
    (first_branch, second_branch, first_dir, second_dir)
}

/// Commits work on task 1's branch and squash-merges it into `main`; returns the PR head and squash commit.
fn make_squash_merged_files(daemon: &Daemon, checkout: &Path, state: &State) -> (String, String) {
    let (first_branch, _second_branch, first_dir, _second_dir) = team_worktrees(daemon, checkout, state);
    std::fs::write(first_dir.join("work.txt"), "squashed\n").unwrap();
    git(&first_dir, &["add", "work.txt"]);
    git(&first_dir, &["commit", "-q", "-m", "squashed work"]);
    let head = git(&first_dir, &["rev-parse", "HEAD"]).trim().to_owned();
    git(checkout, &["merge", "--squash", first_branch.as_str()]);
    git(checkout, &["commit", "-q", "-m", "Squashed work (#1)"]);
    let commit = git(checkout, &["rev-parse", "HEAD"]).trim().to_owned();
    (head, commit)
}

/// Writes `state` as the home's saved state before opening the owner.
fn save_state(daemon: &Daemon, state: &State) {
    std::fs::write(daemon.home.state_file(), state.to_json().unwrap()).unwrap();
}

#[tokio::test]
async fn removing_a_squash_merged_team_bundles_nothing() {
    let scratch = pair_state();
    let daemon = Daemon::new(&scratch, None);
    let dir = checkout();
    let (head, commit) = make_squash_merged_files(&daemon, dir.path(), &scratch);
    let state = squash_merged_state(Some((&head, &commit)));
    save_state(&daemon, &state);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(removal.bundle, None);
    assert_eq!(removal.bundled, Vec::<BranchName>::new());
    assert!(!daemon.home.removed_bundle(&team_id(0)).exists());
    for number in [1, 2] {
        assert!(!daemon.home.worktree_dir(&repo(), &task(number)).exists());
    }
    let notices = daemon.notifications();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("Bundle: none"), "{notices:?}");
    assert!(
        notices[0].contains("all work is merged into the base branch"),
        "{notices:?}"
    );
}

#[tokio::test]
async fn removing_a_squash_merged_branch_without_its_worktree_bundles_nothing() {
    let scratch = pair_state();
    let daemon = Daemon::new(&scratch, None);
    let dir = checkout();
    let (head, commit) = make_squash_merged_files(&daemon, dir.path(), &scratch);
    let first_branch = branch_of(&scratch, 1);
    let first_dir = daemon.home.worktree_dir(&repo(), &task(1));
    git(
        dir.path(),
        &["worktree", "remove", "--force", first_dir.to_str().unwrap()],
    );
    let state = squash_merged_state(Some((&head, &commit)));
    save_state(&daemon, &state);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(removal.bundle, None);
    assert_eq!(removal.bundled, Vec::<BranchName>::new());
    assert_eq!(git(dir.path(), &["branch", "--list", first_branch.as_str()]).trim(), "");
    assert!(!daemon.home.removed_bundle(&team_id(0)).exists());
}

#[tokio::test]
async fn a_squash_merged_worktree_head_bundles_nothing() {
    let scratch = pair_state();
    let daemon = Daemon::new(&scratch, None);
    let dir = checkout();
    let (head, commit) = make_squash_merged_files(&daemon, dir.path(), &scratch);
    let first_branch = branch_of(&scratch, 1);
    let first_dir = daemon.home.worktree_dir(&repo(), &task(1));
    git(
        dir.path(),
        &["worktree", "remove", "--force", first_dir.to_str().unwrap()],
    );
    git(dir.path(), &["branch", "-D", first_branch.as_str()]);
    git(
        dir.path(),
        &["worktree", "add", "-q", "--detach", first_dir.to_str().unwrap(), &head],
    );
    agent_runtime::git::identity::capture(&daemon.home, &first_dir).unwrap();
    let state = squash_merged_state(Some((&head, &commit)));
    save_state(&daemon, &state);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(removal.bundle, None);
    assert_eq!(removal.bundled, Vec::<BranchName>::new());
    assert!(!daemon.home.removed_bundle(&team_id(0)).exists());
}

#[tokio::test]
async fn a_branch_with_commits_after_the_squash_merged_head_is_bundled() {
    let scratch = pair_state();
    let daemon = Daemon::new(&scratch, None);
    let dir = checkout();
    let (head, commit) = make_squash_merged_files(&daemon, dir.path(), &scratch);
    let first_branch = branch_of(&scratch, 1);
    let first_dir = daemon.home.worktree_dir(&repo(), &task(1));
    std::fs::write(first_dir.join("more.txt"), "after the head\n").unwrap();
    git(&first_dir, &["add", "more.txt"]);
    git(&first_dir, &["commit", "-q", "-m", "more work"]);
    let tip = git(&first_dir, &["rev-parse", "HEAD"]).trim().to_owned();
    let state = squash_merged_state(Some((&head, &commit)));
    save_state(&daemon, &state);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    let bundle = daemon.home.removed_bundle(&team_id(0));
    assert_eq!(removal.bundle, Some(abs(&bundle)));
    assert_eq!(removal.bundled, vec![first_branch.clone()]);
    let heads = git(dir.path(), &["bundle", "list-heads", bundle.to_str().unwrap()]);
    assert!(heads.contains(&format!("{tip} refs/heads/{first_branch}")), "{heads}");
    assert!(
        heads.contains(&format!("{tip} refs/agent-removed/{}", task(1))),
        "{heads}"
    );
}

#[tokio::test]
async fn removal_prefers_cached_origin_base_and_falls_back_to_local_base() {
    for cached_origin in [true, false] {
        let scratch = pair_state();
        let daemon = Daemon::new(&scratch, None);
        let dir = checkout();
        let (head, commit) = make_squash_merged_files(&daemon, dir.path(), &scratch);
        if cached_origin {
            let base = git(dir.path(), &["rev-parse", "main^"]).trim().to_owned();
            git(dir.path(), &["update-ref", "refs/remotes/origin/main", &commit]);
            git(dir.path(), &["reset", "--hard", &base]);
        }
        assert_eq!(git(dir.path(), &["remote"]).trim(), "");
        let state = squash_merged_state(Some((&head, &commit)));
        save_state(&daemon, &state);
        let (mut owner, _sinks) = daemon.bare_owner().await;

        let removal = owner
            .remove_request(
                &Client::Cli,
                RemoveRequest {
                    team: team_id(0),
                    force: false,
                },
            )
            .await
            .unwrap()
            .unwrap();

        assert_eq!(removal.bundle, None, "cached_origin={cached_origin}");
        assert_eq!(
            removal.bundled,
            Vec::<BranchName>::new(),
            "cached_origin={cached_origin}"
        );
        assert!(!daemon.home.removed_bundle(&team_id(0)).exists());
    }
}

#[tokio::test]
async fn a_legacy_merged_record_without_receipt_is_judged_by_ancestry() {
    let scratch = pair_state();
    let daemon = Daemon::new(&scratch, None);
    let dir = checkout();
    let (unmerged, merged) = make_team_files(&daemon, dir.path(), &scratch, 1);
    let state = squash_merged_state(None);
    save_state(&daemon, &state);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(removal.bundled, vec![unmerged.clone()]);
    assert!(!removal.bundled.contains(&merged));
    let bundle = daemon.home.removed_bundle(&team_id(0));
    assert_eq!(removal.bundle, Some(abs(&bundle)));
    let heads = git(dir.path(), &["bundle", "list-heads", bundle.to_str().unwrap()]);
    assert!(heads.contains(&format!("refs/heads/{unmerged}")), "{heads}");
    assert!(!heads.contains(&format!("refs/heads/{merged}")), "{heads}");
}

#[tokio::test]
async fn an_unrelated_merge_receipt_does_not_prove_a_branch_merged() {
    let scratch = pair_state();
    let daemon = Daemon::new(&scratch, None);
    let dir = checkout();
    let (first_branch, _second_branch, first_dir, _second_dir) = team_worktrees(&daemon, dir.path(), &scratch);
    std::fs::write(first_dir.join("work.txt"), "unrelated work\n").unwrap();
    git(&first_dir, &["add", "work.txt"]);
    git(&first_dir, &["commit", "-q", "-m", "unrelated work"]);
    git(dir.path(), &["checkout", "-q", "-b", "unrelated-pr", "main"]);
    std::fs::write(dir.path().join("other.txt"), "other work\n").unwrap();
    git(dir.path(), &["add", "other.txt"]);
    git(dir.path(), &["commit", "-q", "-m", "other work"]);
    let head = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_owned();
    git(dir.path(), &["checkout", "-q", "main"]);
    git(dir.path(), &["commit", "--allow-empty", "-qm", "unrelated squash"]);
    let commit = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_owned();
    let state = squash_merged_state(Some((&head, &commit)));
    save_state(&daemon, &state);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(removal.bundled, vec![first_branch]);
    assert_eq!(removal.bundle, Some(abs(&daemon.home.removed_bundle(&team_id(0)))));
}

mod background;

#[tokio::test]
async fn removing_a_team_fails_its_queued_and_running_worker_requests() {
    use std::os::unix::fs::PermissionsExt as _;

    let scripts = tempfile::tempdir().unwrap();
    let bus = scripts.path().join("bus");
    let list = serde_json::json!([
        {"id": 1, "from": "claude-1", "from_task": task(1), "repo": "team-agents", "branch": "main", "status": "queued"},
        {"id": 2, "from": "claude-2", "from_task": task(2), "repo": "team-agents", "branch": "main", "status": "running"},
        {"id": 3, "from": "claude-1", "from_task": task(9), "repo": "team-agents", "branch": "main", "status": "queued"}
    ]);
    std::fs::write(
        &bus,
        format!(
            r#"#!/bin/sh
case "$*" in
  *inv-list*) printf '\n' ;;
  *helper-list*) printf '%s\n' '{list}' ;;
  *helper-set*) printf '%s\n' "$*" >> "$(dirname "$0")/set.log" ;;
  *team-done*) printf '\n' ;;
  *status*) printf '\n' ;;
  *) exit 1 ;;
esac
"#,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let state = pair_state();
    let daemon = Daemon::new(&state, Some(&bus));
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let notes: Vec<(
        agent_runtime::agentbus::RequestId,
        agent_core::ids::TaskId,
        std::path::PathBuf,
    )> = [(1, task(1)), (2, task(2))]
        .map(|(number, task): (u64, agent_core::ids::TaskId)| {
            let note = daemon.home.task_dir(&task).join(format!("worker-wait-{number}.json"));
            std::fs::write(&note, "{}").unwrap();
            (
                agent_runtime::agentbus::RequestId::new(std::num::NonZeroU64::new(number).unwrap()),
                task,
                note,
            )
        })
        .to_vec();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    for (id, task, _) in &notes {
        owner.pool_dispatch.waits_noted.insert(*id, task.clone());
    }

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    let calls = std::fs::read_to_string(scripts.path().join("set.log")).unwrap_or_default();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 2, "{calls}");
    let summary = format!("the requester's task ended: team {} was removed", team_id(0));
    for (line, id) in lines.iter().zip(["1", "2"]) {
        assert!(line.contains(&format!("--id {id}")), "{line}");
        assert!(line.contains("--status failed"), "{line}");
        assert!(line.contains(&summary), "{line}");
    }
    assert!(!calls.contains("--id 3"), "{calls}");
    for (id, _, note) in &notes {
        assert!(!note.exists(), "the wait note {note:?} was not removed");
        assert!(
            !owner.pool_dispatch.waits_noted.contains_key(id),
            "the wait of request {id} was not forgotten"
        );
    }
}

#[tokio::test]
async fn a_removal_that_cannot_set_a_worker_request_names_it_left_behind() {
    use std::os::unix::fs::PermissionsExt as _;

    let scripts = tempfile::tempdir().unwrap();
    let bus = scripts.path().join("bus");
    let list = serde_json::json!([
        {"id": 7, "from": "claude-1", "from_task": task(1), "repo": "team-agents", "branch": "main", "status": "queued"}
    ]);
    std::fs::write(
        &bus,
        format!(
            r#"#!/bin/sh
case "$*" in
  *inv-list*) printf '\n' ;;
  *helper-list*) printf '%s\n' '{list}' ;;
  *helper-set*) exit 1 ;;
  *team-done*) printf '\n' ;;
  *status*) printf '\n' ;;
  *) exit 1 ;;
esac
"#,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let state = pair_state();
    let daemon = Daemon::new(&state, Some(&bus));
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert!(
        removal
            .left_behind
            .iter()
            .any(|line| line.contains("worker request H7") && line.contains("could not be failed")),
        "{:?}",
        removal.left_behind
    );
}

#[tokio::test]
async fn removing_a_team_fails_its_starting_worker_request() {
    use std::os::unix::fs::PermissionsExt as _;

    let scripts = tempfile::tempdir().unwrap();
    let bus = scripts.path().join("bus");
    let list = serde_json::json!([
        {"id": 5, "from": "claude-1", "from_task": task(1), "repo": "team-agents", "branch": "main", "status": "starting"}
    ]);
    std::fs::write(
        &bus,
        format!(
            r#"#!/bin/sh
case "$*" in
  *inv-list*) printf '\n' ;;
  *helper-list*) printf '%s\n' '{list}' ;;
  *helper-set*) printf '%s\n' "$*" >> "$(dirname "$0")/set.log" ;;
  *team-done*) printf '\n' ;;
  *status*) printf '\n' ;;
  *) exit 1 ;;
esac
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let state = pair_state();
    let daemon = Daemon::new(&state, Some(&bus));
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    let calls = std::fs::read_to_string(scripts.path().join("set.log")).unwrap();
    let summary = format!("the requester's task ended: team {} was removed", team_id(0));
    assert!(calls.contains("--id 5"), "{calls}");
    assert!(calls.contains("--status failed"), "{calls}");
    assert!(calls.contains(&summary), "{calls}");
}

#[tokio::test]
async fn a_removal_that_cannot_list_worker_requests_names_it_left_behind() {
    use std::os::unix::fs::PermissionsExt as _;

    let scripts = tempfile::tempdir().unwrap();
    let bus = scripts.path().join("bus");
    std::fs::write(
        &bus,
        r#"#!/bin/sh
case "$*" in
  *inv-list*) printf '\n' ;;
  *helper-list*) exit 1 ;;
  *team-done*) printf '\n' ;;
  *status*) printf '\n' ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let state = pair_state();
    let daemon = Daemon::new(&state, Some(&bus));
    let dir = checkout();
    make_team_files(&daemon, dir.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    let lines: Vec<&String> = removal
        .left_behind
        .iter()
        .filter(|line| line.contains("open worker requests on the bus cannot be read"))
        .collect();
    assert_eq!(lines.len(), 1, "{:?}", removal.left_behind);
}
