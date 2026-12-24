//! A member the harness stopped for being outside every round is given the next item of its team (#559).

use agent_core::ids::RoundId;
use agent_core::state::{Crew, ItemPhase, MergeMode, NewRun, State, TaskListText, Team, TeamMembers};
use agent_core::status::TaskStatus;
use agent_runtime::outside_round_notice::Record;
use tracing_subscriber::layer::SubscriberExt;

use crate::daemon::owner::fixture::Daemon;
use crate::daemon::owner::outside_round::When;
use crate::fixtures::{at, member, normal, repo, task, team_id};

use super::{Events, status};

mod acceptance;

/// The task list for the resume tests: two independent features, each with one item.
const TWO_ITEMS: &str = "\
Two independent features.

1. First feature
[ ] 1.1 First item
    Do it.
    Expected result:
    - it works
    Checks:
    - run it

2. Second feature
[ ] 2.1 Second item
    Do that.
    Expected result:
    - it works too
    Checks:
    - run it
";

/// The round of these tests.
fn round() -> RoundId {
    "round-20261204-010001-r1r2".parse().unwrap()
}

/// A team with coordinator (task 1), member A (task 2) holding an open round for item 1.1,
/// and member B (task 3) ready to take item 2.1. The coordinator is stopped.
fn team_with_open_round_and_pending_item() -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![member(2, normal("claude-2")), member(3, normal("claude-3"))],
        workers: vec![],
    })
    .unwrap();
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(TWO_ITEMS.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    // Coordinator is stopped.
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    // Member A holds an open round for item 1.1.
    let item_1_1: agent_core::ids::ItemId = "1.1".parse().unwrap();
    state.open_round(&team_id(0), round(), Some(item_1_1), at(1)).unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            item_1_1,
            ItemPhase::InProgress {
                assignee: "claude-2".parse().unwrap(),
                branch: "agents/claude-2/task-1.1".parse().unwrap(),
            },
        )
        .unwrap();
    // Give member A a run that worked for the round.
    let run_a: agent_core::ids::RunId = "run-20261204-010002-a1a2".parse().unwrap();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(2),
            NewRun {
                id: run_a,
                at: at(2),
                session: None,
                rounds: vec![round()],
            },
        )
        .unwrap();
    // Member B is already Queued by default; no transition needed.
    state
}

// ---- R9: a stopped-by-harness member is given the next item -------------------------------------

/// Stops member B (task 3) via `stop_outside_round` and verifies it is given the next item.
#[tokio::test]
async fn a_member_stopped_by_the_harness_is_given_the_next_item() {
    let daemon = Daemon::new(&team_with_open_round_and_pending_item(), None);
    daemon.scenario(3, "hold");
    // The worktree needs a git repository for the branch switch to succeed.
    let worktree = daemon.home.worktree_dir(&repo(), &task(3));
    std::process::Command::new("git")
        .arg("init")
        .current_dir(&worktree)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["checkout", "-b", "main"])
        .current_dir(&worktree)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "--allow-empty", "-m", "init"])
        .current_dir(&worktree)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    daemon.attach_origin(&worktree);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    // Stop member B (task 3) as if it ran outside every round.
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    assert_eq!(status(&owner, 3), TaskStatus::Stopped);

    // Trigger dispatch: look_after calls assign_items.
    owner.look_after(&team_id(0)).await.unwrap();

    // Member B is now Queued because it was given item 2.1.
    assert_eq!(status(&owner, 3), TaskStatus::Queued);

    // The assign decision row is logged.
    let decisions = events.named("decision_taken");
    let assign = decisions
        .iter()
        .find(|fields| fields.get("decision").map(String::as_str) == Some("assign"));
    assert!(
        assign.is_some(),
        "expected an `assign` decision row, got: {decisions:?}"
    );
    let assign = assign.unwrap();
    assert!(
        assign["input"].contains(&task(3).to_string()),
        "expected input to contain {}, got {assign:?}",
        task(3)
    );
    assert!(assign["result"].contains("resumed: stopped outside every round"));
}

// ---- R10: agent stop clears notice and prevents resume -------------------------------------------

/// An `agent stop` after an outside-round stop clears the notice and keeps the task Stopped.
#[tokio::test]
async fn agent_stop_after_outside_round_stop_clears_notice_and_prevents_resume() {
    let daemon = Daemon::new(&team_with_open_round_and_pending_item(), None);
    daemon.scenario(3, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    // Stop member B via the harness.
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    assert_eq!(status(&owner, 3), TaskStatus::Stopped);
    // The notice file exists.
    let notice_path = daemon.home.task_dir(&task(3)).join("outside-round-notice.json");
    assert!(
        notice_path.try_exists().unwrap(),
        "notice file should exist after harness stop"
    );

    // Now agent stop on B. If B is already Stopped, the control may be refused,
    // but the notice removal should still happen.
    let request = agent_core::protocol::ControlRequest {
        target: agent_core::protocol::Target::Task(task(3)),
    };
    let _result = owner
        .control_request(
            &agent_core::protocol::Client::Cli,
            crate::daemon::control::Steer::Stop,
            &request.target,
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();

    // The notice file is gone.
    assert!(
        !notice_path.try_exists().unwrap(),
        "notice file should be removed by agent stop"
    );

    // B stays Stopped and is not given an item.
    assert_eq!(status(&owner, 3), TaskStatus::Stopped);
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(
        status(&owner, 3),
        TaskStatus::Stopped,
        "B must stay Stopped after agent stop"
    );
}

// ---- R11: no fitting item ------------------------------------------------------------------------

/// A team where item 2.1 is already done (marked `[x]`), so there is no pending item for member B.
fn team_with_no_pending_item() -> State {
    let task_list = "\
Two features, one done.

1. First feature
[ ] 1.1 First item
    Do it.
    Expected result:
    - it works
    Checks:
    - run it

2. Second feature
[x] 2.1 Second item
    Already done.
";
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![member(2, normal("claude-2")), member(3, normal("claude-3"))],
        workers: vec![],
    })
    .unwrap();
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(task_list.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    // Coordinator is stopped.
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    // Member A holds an open round for item 1.1.
    let item_1_1: agent_core::ids::ItemId = "1.1".parse().unwrap();
    state.open_round(&team_id(0), round(), Some(item_1_1), at(1)).unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            item_1_1,
            ItemPhase::InProgress {
                assignee: "claude-2".parse().unwrap(),
                branch: "agents/claude-2/task-1.1".parse().unwrap(),
            },
        )
        .unwrap();
    let run_a: agent_core::ids::RunId = "run-20261204-010002-a1a2".parse().unwrap();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(2),
            NewRun {
                id: run_a,
                at: at(2),
                session: None,
                rounds: vec![round()],
            },
        )
        .unwrap();
    // Member B is already Queued by default; no transition needed.
    state
}

/// A member stopped by the harness with no fitting item stays Stopped.
#[tokio::test]
async fn a_stopped_by_harness_member_with_no_fitting_item_stays_stopped() {
    let daemon = Daemon::new(&team_with_no_pending_item(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    // Stop member B via the harness.
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    assert_eq!(status(&owner, 3), TaskStatus::Stopped);

    // Three looks should not change B's status since there is no pending item.
    for _ in 0..3 {
        owner.look_after(&team_id(0)).await.unwrap();
        assert_eq!(
            status(&owner, 3),
            TaskStatus::Stopped,
            "B must stay Stopped when there is no fitting item"
        );
    }
}

// ---- R13: fixture with legacy notice record ------------------------------------------------------

/// A fixture task directory with today's `outside-round-notice.json` beside a Stopped member.
fn state_with_notice_fixture() -> State {
    let mut state = team_with_open_round_and_pending_item();
    // Member B is stopped.
    state
        .find_task_mut(&task(3))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    state
}

/// A fixture task directory with today's notice JSON loads and the member is given the next item.
#[tokio::test]
async fn a_fixture_notice_record_loads_and_member_gets_next_item() {
    let daemon = Daemon::new(&state_with_notice_fixture(), None);
    daemon.scenario(3, "hold");

    // The worktree needs a git repository for the branch switch to succeed.
    let worktree = daemon.home.worktree_dir(&repo(), &task(3));
    std::process::Command::new("git")
        .arg("init")
        .current_dir(&worktree)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["checkout", "-b", "main"])
        .current_dir(&worktree)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "--allow-empty", "-m", "init"])
        .current_dir(&worktree)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    daemon.attach_origin(&worktree);

    // Write the fixture notice record directly to the task directory.
    std::fs::create_dir_all(daemon.home.task_dir(&task(3))).unwrap();
    let record = Record {
        after: Some("run-20261204-010009-f9f9".parse().unwrap()),
        rearmed_by: None,
    };
    let json = serde_json::to_string(&record).unwrap();
    std::fs::write(daemon.home.task_dir(&task(3)).join("outside-round-notice.json"), json).unwrap();

    let (mut owner, _sinks) = daemon.bare_owner().await;

    // The notice file exists.
    assert!(
        daemon
            .home
            .task_dir(&task(3))
            .join("outside-round-notice.json")
            .try_exists()
            .unwrap(),
        "the fixture notice record should be on disk"
    );

    // Trigger dispatch.
    owner.look_after(&team_id(0)).await.unwrap();

    // Member B is now Queued because it was given item 2.1.
    assert_eq!(status(&owner, 3), TaskStatus::Queued);
}
