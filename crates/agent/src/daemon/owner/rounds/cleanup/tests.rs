//! Which tasks a closing round may take the build directory of: not those another open round of the team still holds.

use agent_core::ids::{RoundId, RunId};
use agent_core::state::{NewRun, RoundEnd, State};

use super::held_by_open_round;
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{at, repo, task, team_id, team_state};

/// The round of item 1.1 of the sample team.
fn first_round() -> RoundId {
    "round-20261204-010101-aaaa".parse().unwrap()
}

/// The round of item 1.2 of the sample team.
fn second_round() -> RoundId {
    "round-20261204-010102-bbbb".parse().unwrap()
}

/// A run of the task `n` that serves `rounds`; `serial` makes its ID unique.
fn run_of(state: &mut State, n: u32, rounds: &[RoundId], serial: u32) {
    let id: RunId = format!("run-20261204-0101{serial:02}-abcd").parse().unwrap();
    state
        .begin_run(
            &task(n),
            NewRun {
                id,
                at: at(serial),
                session: None,
                rounds: rounds.to_vec(),
            },
        )
        .unwrap();
}

/// The sample team with both rounds open: the member (task 2) works for the first alone, the worker (task 3) for both,
/// and the coordinator (task 1) has a run for the first only, though it leads both.
fn two_open_rounds() -> State {
    let mut state = team_state();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round(first_round(), Some("1.1".parse().unwrap()), at(0))
            .unwrap();
        team.open_round(second_round(), Some("1.2".parse().unwrap()), at(0))
            .unwrap();
    }
    run_of(&mut state, 2, &[first_round()], 1);
    run_of(&mut state, 3, &[first_round(), second_round()], 2);
    run_of(&mut state, 1, &[first_round()], 3);
    state
}

#[test]
fn a_task_of_another_open_round_is_held() {
    let state = two_open_rounds();
    let team = state.team(&team_id(0)).unwrap();

    assert!(held_by_open_round(team, &task(3), &first_round()));
}

#[test]
fn the_coordinator_is_held_while_another_round_is_open() {
    let state = two_open_rounds();
    let team = state.team(&team_id(0)).unwrap();

    assert!(held_by_open_round(team, &task(1), &first_round()));
}

#[test]
fn a_task_of_the_closing_round_alone_is_not_held() {
    let state = two_open_rounds();
    let team = state.team(&team_id(0)).unwrap();

    assert!(!held_by_open_round(team, &task(2), &first_round()));
}

#[test]
fn nothing_is_held_when_the_closing_round_is_the_last_open_one() {
    let mut state = two_open_rounds();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .close_round(&second_round(), at(10), RoundEnd::Abandoned)
        .unwrap();
    let team = state.team(&team_id(0)).unwrap();

    for n in [1, 2, 3] {
        assert!(!held_by_open_round(team, &task(n), &first_round()), "task {n}");
    }
}

#[test]
fn a_task_whose_other_round_is_closed_is_not_held() {
    let mut state = team_state();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round(first_round(), Some("1.1".parse().unwrap()), at(0))
            .unwrap();
        team.open_round(second_round(), Some("1.2".parse().unwrap()), at(0))
            .unwrap();
    }
    run_of(&mut state, 2, &[first_round(), second_round()], 1);
    assert!(held_by_open_round(
        state.team(&team_id(0)).unwrap(),
        &task(2),
        &first_round()
    ));
    state
        .team_mut(&team_id(0))
        .unwrap()
        .close_round(&second_round(), at(10), RoundEnd::Abandoned)
        .unwrap();
    let team = state.team(&team_id(0)).unwrap();

    assert!(!held_by_open_round(team, &task(2), &first_round()));
}

/// A daemon of `state` whose tasks each have a worktree with `target/marker`.
fn daemon_with_builds(state: &State) -> Daemon {
    let daemon = Daemon::new(state, None);
    for n in 1..=3 {
        let target = daemon.home.worktree_dir(&repo(), &task(n)).join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("marker"), "built").unwrap();
    }
    daemon
}

/// The marker of the build directory of task `n`.
fn marker(daemon: &Daemon, n: u32) -> std::path::PathBuf {
    daemon.home.worktree_dir(&repo(), &task(n)).join("target/marker")
}

/// Takes every removal the owner has started and lets it act on the outcome.
async fn finish_removals(owner: &mut Owner) {
    while let Some(joined) = owner.disk_jobs.join_next_with_id().await {
        owner.disk_job_done(joined).await;
    }
}

#[tokio::test]
async fn a_closing_round_keeps_the_build_directory_of_a_task_another_open_round_holds() {
    let daemon = daemon_with_builds(&two_open_rounds());
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.cleanup_round_targets(&team_id(0), &first_round());
    finish_removals(&mut owner).await;

    assert!(!marker(&daemon, 2).exists(), "the member of the closing round");
    assert!(marker(&daemon, 1).exists(), "the coordinator leads the other round");
    assert!(marker(&daemon, 3).exists(), "the worker of the other round");
}

#[tokio::test]
async fn the_last_round_takes_the_coordinators_build_directory_too() {
    let mut state = team_state();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round(first_round(), Some("1.1".parse().unwrap()), at(0))
            .unwrap();
        team.open_round(second_round(), Some("1.2".parse().unwrap()), at(0))
            .unwrap();
    }
    run_of(&mut state, 3, &[second_round()], 2);
    state
        .team_mut(&team_id(0))
        .unwrap()
        .close_round(&first_round(), at(10), RoundEnd::Abandoned)
        .unwrap();
    let daemon = daemon_with_builds(&state);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.cleanup_round_targets(&team_id(0), &second_round());
    finish_removals(&mut owner).await;

    assert!(!marker(&daemon, 3).exists(), "the worker of the closing round");
    assert!(
        !marker(&daemon, 1).exists(),
        "the coordinator, whose runs name no round"
    );
}

/// The sample team with the first round open, a run of the coordinator (task 1) for it that is going, and a build
/// directory for every task; the owner of it, and the daemon that holds its home.
async fn lead_running_in_the_only_round() -> (Daemon, Owner) {
    let mut state = team_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(first_round(), Some("1.1".parse().unwrap()), at(0))
        .unwrap();
    run_of(&mut state, 1, &[first_round()], 1);
    let daemon = daemon_with_builds(&state);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.in_flight.insert(task(1));
    owner.cleanup_round_targets(&team_id(0), &first_round());
    (daemon, owner)
}

#[tokio::test]
async fn a_deferred_removal_is_dropped_when_another_round_holds_the_task_by_the_end_of_the_run() {
    let (daemon, mut owner) = lead_running_in_the_only_round().await;
    assert!(
        owner.deferred_targets.contains_key(&task(1)),
        "the run goes on, so the removal waits for its end"
    );
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(second_round(), Some("1.2".parse().unwrap()), at(20))
        .unwrap();
    owner.in_flight.remove(&task(1));

    owner.release_deferred_target(&task(1));
    finish_removals(&mut owner).await;

    assert!(marker(&daemon, 1).exists(), "a round opened meanwhile holds the lead");
    assert!(!owner.deferred_targets.contains_key(&task(1)));
}

#[tokio::test]
async fn a_deferred_removal_is_made_when_no_round_holds_the_task_by_the_end_of_the_run() {
    let (daemon, mut owner) = lead_running_in_the_only_round().await;
    owner.in_flight.remove(&task(1));

    owner.release_deferred_target(&task(1));
    finish_removals(&mut owner).await;

    assert!(!marker(&daemon, 1).exists());
}

/// A writer that collects what the subscriber of a test prints.
#[derive(Clone, Default)]
struct LogBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_kept_build_directory_is_recorded_as_a_decision() {
    let daemon = daemon_with_builds(&two_open_rounds());
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::DEBUG)
        .without_time()
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    owner.cleanup_round_targets(&team_id(0), &first_round());

    let log = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
    for held in [task(1), task(3)] {
        let kept = log.lines().any(|line| {
            line.contains("build_directory")
                && line.contains(&format!("task={held}, round={}", first_round()))
                && line.contains("kept: another open round holds the task")
        });
        assert!(kept, "{held}: {log}");
    }
    assert!(
        !log.lines()
            .any(|line| line.contains("build_directory") && line.contains(&format!("task={}", task(2)))),
        "{log}"
    );
}
