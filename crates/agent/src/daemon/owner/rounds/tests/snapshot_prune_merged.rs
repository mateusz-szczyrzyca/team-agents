//! The daemon removes every numbered snapshot of a round when the round is merged, keeps all of a round that ended otherwise,
//! and at its start removes the snapshots of rounds that were merged before.

use std::time::{Duration, Instant};

use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::protocol::Reply;
use agent_core::protocol::{Client, Command, ControlRequest, Target};
use agent_core::snapshot_prune::PruneReason;
use agent_core::state::{ItemPhase, MergeMode};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{ONE, PATIENCE, Rig, git, investigator, normal};
use crate::client::Connection;

/// A published lead whose first run waits for the daemon's stop and whose second run does its work, two approving reviewers.
async fn rig_cut_once() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "gated,work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// Like [`rig_cut_once`], but the second run of the lead is held until the daemon stops it, so a stop always meets a
/// live task: with `work`, the second run could finish before the stop arrives and the stop would refuse.
async fn rig_cut_once_then_held() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "gated,hold-done:held"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// Stops the daemon while the first run of `task` waits, and starts it again: its restart snapshots the worktree.
async fn cut_first_run(rig: &mut Rig, task: &TaskId) {
    let deadline = Instant::now() + PATIENCE;
    while !rig.worktree(task).join(".fake-committed-1").exists() {
        assert!(Instant::now() < deadline, "the first run did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    rig.stop().await.unwrap();
    rig.start().await;
}

/// The numbers of the numbered snapshot references of `task` in `round` that the repository holds, ascending.
fn kept_numbers(rig: &Rig, round: &RoundId, task: &TaskId) -> Vec<u32> {
    let prefix = format!("refs/agents/snapshots/{round}/{task}/");
    let listed = git(&rig.repo, &["for-each-ref", "--format=%(refname)", &prefix]);
    let mut numbers: Vec<u32> = listed
        .lines()
        .filter_map(|reference| reference.strip_prefix(&prefix)?.parse().ok())
        .collect();
    numbers.sort_unstable();
    numbers
}

/// Waits until the repository holds exactly the snapshots `expected` of `task` in `round`.
async fn wait_for_numbers(rig: &Rig, round: &RoundId, task: &TaskId, expected: &[u32]) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let found = kept_numbers(rig, round, task);
        if found == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the snapshots are {found:?}, not {expected:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The round the team opened.
fn round_of(rig: &Rig, team: &TeamId) -> RoundId {
    let reader = Reader::open(&rig.home.history_file()).unwrap();
    reader
        .rounds_of_team(team)
        .unwrap()
        .first()
        .expect("the team opened a round")
        .value
        .round
        .clone()
}

/// What the history says was pruned of `task` in `round`, for `reason`: the numbers, oldest first.
fn pruned_for(rig: &Rig, round: &RoundId, task: &TaskId, reason: PruneReason) -> Vec<u32> {
    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let mut numbers: Vec<u32> = reader
        .snapshot_prunes_of_round(round)
        .unwrap()
        .iter()
        .filter(|prune| &prune.task == task && prune.reason == reason)
        .flat_map(|prune| prune.numbers.iter().copied())
        .collect();
    numbers.sort_unstable();
    numbers
}

#[tokio::test]
async fn a_merged_round_has_no_snapshot_left_and_the_history_says_why() {
    let mut rig = rig_cut_once().await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let task = tasks[0].clone();
    cut_first_run(&mut rig, &task).await;
    let round = round_of(&rig, &team);
    wait_for_numbers(&rig, &round, &task, &[1]).await;

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    wait_for_numbers(&rig, &round, &task, &[]).await;
    rig.stop().await.unwrap();

    assert_eq!(pruned_for(&rig, &round, &task, PruneReason::RoundMerged), vec![1]);
}

#[tokio::test]
async fn a_round_closed_by_a_stop_keeps_all_of_its_snapshots() {
    let mut rig = rig_cut_once_then_held().await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let task = tasks[0].clone();
    cut_first_run(&mut rig, &task).await;
    let round = round_of(&rig, &team);
    wait_for_numbers(&rig, &round, &task, &[1]).await;

    Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Stop(ControlRequest {
                target: Target::Team(team.clone()),
            }),
        )
        .await
        .unwrap();
    rig.status_is(&task, TaskStatus::Stopped).await;
    rig.stop().await.unwrap();
    rig.start().await;
    rig.stop().await.unwrap();

    assert_eq!(kept_numbers(&rig, &round, &task), vec![1]);
    assert_eq!(
        pruned_for(&rig, &round, &task, PruneReason::RoundMerged),
        Vec::<u32>::new()
    );
}

#[tokio::test]
async fn the_start_removes_the_snapshots_of_a_round_merged_before_once_and_says_how_many() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let state = rig
        .item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
    let task = tasks[0].clone();
    let round = round_of(&rig, &team);
    // A reviewer's worktree that holds unpublished work stays after the merge, so the daemon has a worktree of the repository.
    let reviewer = state.team(&team).unwrap().reviewers()[0].task().clone();
    std::fs::write(rig.worktree(&reviewer).join("unpublished.txt"), "keep this work\n").unwrap();
    rig.github.merged_by_a_human(1);
    rig.start().await;
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    // The snapshots an earlier version left under the merged round.
    for number in ["7", "8"] {
        let reference = format!("refs/agents/snapshots/{round}/{task}/{number}");
        git(&rig.repo, &["update-ref", &reference, "HEAD"]);
    }
    assert_eq!(kept_numbers(&rig, &round, &task), vec![7, 8]);
    rig.start().await;
    wait_for_numbers(&rig, &round, &task, &[]).await;
    rig.stop().await.unwrap();
    rig.start().await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let said: Vec<_> = logs
        .iter()
        .filter(|entry| {
            entry.event() == LogEvent::RoundChanged
                && entry
                    .fields()
                    .get("change")
                    .is_some_and(|change| change == "snapshots_pruned")
        })
        .map(|entry| entry.fields().get("count").cloned())
        .collect();
    assert_eq!(said, vec![Some(serde_json::json!(2))], "{logs:?}");
}

#[tokio::test]
async fn the_start_removes_the_snapshots_of_a_merged_round_when_every_worktree_is_gone() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let state = rig
        .item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
    let task = tasks[0].clone();
    let round = round_of(&rig, &team);
    let reviewer = state.team(&team).unwrap().reviewers()[0].task().clone();
    rig.github.merged_by_a_human(1);
    rig.start().await;
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    // The merge recorded the checkout of the repository. Now every worktree of it goes: a clean worktree of a merged
    // round is removed by the daemon, so the start has the record to prune from.
    for dir in [rig.worktree(&task), rig.worktree(&reviewer)] {
        if dir.exists() {
            let text = dir.to_str().unwrap().to_owned();
            git(&rig.repo, &["worktree", "remove", "--force", &text]);
        }
        assert!(!dir.exists(), "{} is still there", dir.display());
    }
    for number in ["7", "8"] {
        let reference = format!("refs/agents/snapshots/{round}/{task}/{number}");
        git(&rig.repo, &["update-ref", &reference, "HEAD"]);
    }
    assert_eq!(kept_numbers(&rig, &round, &task), vec![7, 8]);

    rig.start().await;
    wait_for_numbers(&rig, &round, &task, &[]).await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_leftover_directory_without_a_git_is_not_taken_for_a_worktree_at_the_start() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
    let task = tasks[0].clone();
    let round = round_of(&rig, &team);
    rig.github.merged_by_a_human(1);
    rig.start().await;
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    // The worktrees of the repository are gone, and a directory that is no worktree is left in its place: the start must
    // not run git in it, so it logs no failure about the repository.
    let worktree = rig.worktree(&task);
    if worktree.exists() {
        let text = worktree.to_str().unwrap().to_owned();
        git(&rig.repo, &["worktree", "remove", "--force", &text]);
    }
    let leftover = worktree.parent().unwrap().join("task-20261207-000000-lft0");
    std::fs::create_dir_all(&leftover).unwrap();
    git(
        &rig.repo,
        &["update-ref", &format!("refs/agents/snapshots/{round}/{task}/7"), "HEAD"],
    );

    rig.start().await;
    wait_for_numbers(&rig, &round, &task, &[]).await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let failures: Vec<_> = logs
        .iter()
        .filter(|entry| entry.event() == LogEvent::SnapshotFailed)
        .filter(|entry| entry.fields().get("repo").is_some_and(|repo| repo == "example"))
        .collect();
    assert!(
        failures.is_empty(),
        "the start logged snapshot failures for the repository: {}",
        failures.len()
    );
}

#[tokio::test]
async fn the_start_applies_the_retention_to_an_open_round_that_takes_no_snapshot() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let task = tasks[0].clone();
    rig.status_is(&task, TaskStatus::Running).await;
    // A paused task has no run going, so the stop takes no snapshot, and its round stays open.
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Pause(ControlRequest {
                target: Target::Team(team.clone()),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    rig.status_is(&task, TaskStatus::Paused).await;
    rig.stop().await.unwrap();
    let round = round_of(&rig, &team);
    // Five snapshots left by an earlier run whose removal failed, under the open round.
    for number in 1..=5 {
        let reference = format!("refs/agents/snapshots/{round}/{task}/{number}");
        git(&rig.repo, &["update-ref", &reference, "HEAD"]);
    }

    rig.start().await;
    wait_for_numbers(&rig, &round, &task, &[3, 4, 5]).await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_removal_that_failed_is_tried_again_at_the_next_start_without_a_new_snapshot() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let task = tasks[0].clone();
    rig.status_is(&task, TaskStatus::Running).await;
    // A paused task has no run going, so no start takes a snapshot of it: only the retention at the start can remove.
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Pause(ControlRequest {
                target: Target::Team(team.clone()),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    rig.status_is(&task, TaskStatus::Paused).await;
    rig.stop().await.unwrap();
    let round = round_of(&rig, &team);
    for number in 1..=5 {
        let reference = format!("refs/agents/snapshots/{round}/{task}/{number}");
        git(&rig.repo, &["update-ref", &reference, "HEAD"]);
    }
    // A lock file of the reference makes its removal fail, as a removal that failed before did.
    let lock = rig
        .repo
        .join(format!(".git/refs/agents/snapshots/{round}/{task}/1.lock"));
    std::fs::write(&lock, "").unwrap();

    rig.start().await;
    wait_for_numbers(&rig, &round, &task, &[1, 3, 4, 5]).await;
    rig.stop().await.unwrap();

    std::fs::remove_file(&lock).unwrap();
    rig.start().await;
    wait_for_numbers(&rig, &round, &task, &[3, 4, 5]).await;
    rig.stop().await.unwrap();
}
