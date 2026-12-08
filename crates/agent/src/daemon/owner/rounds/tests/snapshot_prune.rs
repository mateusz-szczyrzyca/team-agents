//! The daemon removes the numbered snapshots of a task beyond `[snapshot] keep` when it takes a new one, and a failure to
//! remove one never stops the run.

use std::time::{Duration, Instant};

use agent_core::ids::{RoundId, TaskId};
use agent_core::log::LogEvent;
use agent_core::snapshot_prune::PruneReason;
use agent_core::state::MergeMode;
use agent_runtime::history::Reader;

use super::rig::{PATIENCE, Rig, git, investigator, normal};

/// A rig of one agent whose first `cuts` runs wait for the daemon's stop, then finish, with `[snapshot] keep = keep`.
async fn rig_cut_often(cuts: usize, keep: u32) -> Rig {
    let scenario: &'static str = Box::leak(format!("{}done", "gated,".repeat(cuts)).into_boxed_str());
    let rig = Rig::new(
        &[
            normal("claude-1", scenario),
            investigator("inv-r1", "done"),
            investigator("inv-r2", "done"),
        ],
        5,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}\n[snapshot]\nkeep = {keep}\n")).unwrap();
    rig
}

/// Waits until the task has had `runs` runs, each of which committed its file and waits for the daemon.
async fn wait_for_run(rig: &Rig, task: &TaskId, runs: u32) {
    let deadline = Instant::now() + PATIENCE;
    while !rig.worktree(task).join(format!(".fake-committed-{runs}")).exists() {
        assert!(Instant::now() < deadline, "run {runs} did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Stops the daemon while run `run` of the task waits, and starts it again: its restart snapshots the worktree.
async fn cut_run(rig: &mut Rig, task: &TaskId, run: u32) {
    wait_for_run(rig, task, run).await;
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

/// Waits until the repository holds exactly the snapshots `expected` of `task` in `round`: the restart takes them after its
/// start has returned.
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

/// Waits until the daemon has logged a snapshot failure about a prune: only then has git met the lock, and the lock may go.
async fn wait_for_prune_failure(rig: &Rig) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
        if logs
            .iter()
            .any(|entry| entry.event() == LogEvent::SnapshotFailed && entry.message().contains("prune"))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the failed prune was not logged: {} entries",
            logs.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The round the team opened.
fn round_of(rig: &Rig, team: &agent_core::ids::TeamId) -> RoundId {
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

#[tokio::test]
async fn a_restart_leaves_a_task_the_newest_snapshots_beyond_which_are_removed_and_recorded() {
    let mut rig = rig_cut_often(3, 2).await;
    rig.start().await;
    let (team, tasks) = rig
        .run(&["claude-1"], "Finish the work.", MergeMode::Autopilot, None)
        .await;
    let task = tasks[0].clone();
    for run in 1..=3 {
        cut_run(&mut rig, &task, run).await;
    }
    rig.stop().await.unwrap();

    let round = round_of(&rig, &team);
    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let taken: Vec<u32> = reader
        .snapshots_of_round(&round)
        .unwrap()
        .iter()
        .filter(|snapshot| snapshot.task == task)
        .map(|snapshot| snapshot.number)
        .collect();
    assert!(taken.len() >= 3, "three cuts took at least three snapshots: {taken:?}");
    let newest: Vec<u32> = taken.iter().rev().take(2).rev().copied().collect();
    assert_eq!(kept_numbers(&rig, &round, &task), newest);
    let pruned: Vec<u32> = reader
        .snapshot_prunes_of_round(&round)
        .unwrap()
        .iter()
        .filter(|prune| prune.task == task && prune.reason == PruneReason::BeyondKeep)
        .flat_map(|prune| prune.numbers.iter().copied())
        .collect();
    let older: Vec<u32> = taken
        .iter()
        .copied()
        .filter(|number| !newest.contains(number))
        .collect();
    assert_eq!(pruned, older);
}

#[tokio::test]
async fn a_reference_that_cannot_be_removed_is_logged_the_run_goes_on_and_the_next_snapshot_removes_it() {
    let mut rig = rig_cut_often(3, 1).await;
    rig.start().await;
    let (team, tasks) = rig
        .run(&["claude-1"], "Finish the work.", MergeMode::Autopilot, None)
        .await;
    let task = tasks[0].clone();
    cut_run(&mut rig, &task, 1).await;
    let round = round_of(&rig, &team);
    wait_for_numbers(&rig, &round, &task, &[1]).await;
    // A lock beside a reference makes git refuse to delete it: the removal fails the way a busy repository's would.
    let lock = rig
        .repo
        .join(".git/refs/agents/snapshots")
        .join(round.as_str())
        .join(task.as_str())
        .join("1.lock");
    std::fs::write(&lock, b"").unwrap();

    cut_run(&mut rig, &task, 2).await;
    wait_for_numbers(&rig, &round, &task, &[1, 2]).await;
    wait_for_prune_failure(&rig).await;
    std::fs::remove_file(&lock).unwrap();
    cut_run(&mut rig, &task, 3).await;
    wait_for_numbers(&rig, &round, &task, &[3]).await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(
        logs.iter()
            .any(|entry| entry.event() == LogEvent::SnapshotFailed && entry.message().contains("prune")),
        "{logs:?}"
    );
}
