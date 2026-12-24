//! The wait of a round whose task the human paused (#583): `agent unpause`, not an answer, also after a restart of the
//! daemon.

use std::sync::Arc;

use agent_core::decide::wait::{Obligation, Waiting};
use agent_core::history::MaxTextBytes;
use agent_core::ids::{RoundId, TeamId};
use agent_core::protocol::{Client, Target};
use agent_core::state::{NewRun, RunEnd, State};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, Started};

use crate::daemon::control::{Halt, Steer};
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{at, run, task, team_id, team_state};

/// A history that fails the test when it cannot write.
#[derive(Debug)]
struct Strict;

impl agent_runtime::history::Reporter for Strict {
    fn report(&self, problem: &agent_runtime::history::Problem) {
        panic!("history failed: {problem:?}");
    }
}

/// The sample team with the round of item 1.1 open; every task is queued.
fn open_round() -> (State, TeamId, RoundId) {
    let mut state = team_state();
    let team = team_id(0);
    let round: RoundId = "round-20261119-090001-wait".parse().unwrap();
    state
        .team_mut(&team)
        .unwrap()
        .open_round(round.clone(), Some("1.1".parse().unwrap()), at(10))
        .unwrap();
    (state, team, round)
}

/// The task `number` has run for `round` and runs no more: its run started at second 40 and ended `Done` at second 50.
fn ran_in(state: &mut State, team: &TeamId, round: &RoundId, number: u32) {
    let mut found = state.team_mut(team).unwrap();
    found
        .begin_run(
            &task(number),
            NewRun {
                id: run(10 + number),
                at: at(40),
                session: None,
                rounds: vec![round.clone()],
            },
        )
        .unwrap();
    let (_, mut member) = found.find_mut(&task(number)).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member
        .end_run(
            at(50),
            RunEnd::Reported {
                outcome: RunOutcome::Sleeping,
            },
        )
        .unwrap();
    member.transition(TaskStatus::Waiting).unwrap();
}

/// The human has a question open of the task `number`, which has run for `round`.
fn asks(state: &mut State, team: &TeamId, number: u32) {
    let mut found = state.team_mut(team).unwrap();
    let (_, mut member) = found.find_mut(&task(number)).unwrap();
    let file = agent_core::config::AbsolutePath::try_from("/home/dev/agents/tasks/questions-1.md".to_owned()).unwrap();
    member
        .ask_question(agent_core::state::Question::new(
            std::num::NonZeroU32::MIN,
            file,
            at(45),
        ))
        .unwrap();
}

/// Sends the human's `steer` of the task `number` to `owner`, which applies it.
async fn control(owner: &mut Owner, steer: Steer, number: u32) {
    owner
        .control_request(
            &Client::Cli,
            steer,
            &Target::Task(task(number)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap()
        .unwrap();
}

/// What `owner` says `round` of `team` waits for: the wait and its line.
fn wait_of(owner: &Owner, team: &TeamId, round: &RoundId) -> (Option<Waiting>, Option<String>) {
    let found = owner.parts.state.team(team).unwrap();
    let round = found.round(round).unwrap();
    (owner.waiting_for(found, round), owner.wait_line(found, round))
}

/// A history written to the history file of `daemon`.
fn history_of(daemon: &Daemon) -> Started {
    History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(Strict),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap()
}

// Rule (#583): what the human owes for a task they paused is `agent unpause`, not an answer: the line names the task
// and when it was paused, for a lead and for a member.
#[tokio::test]
async fn a_round_whose_task_the_human_paused_waits_for_the_human_to_unpause_it() {
    for number in [1, 2] {
        let (mut state, team, round) = open_round();
        ran_in(&mut state, &team, &round, number);
        let daemon = Daemon::new(&state, None);
        daemon.clock.advance(time::Duration::seconds(60));
        let (mut owner, _sinks) = daemon.bare_owner().await;

        control(&mut owner, Steer::Pause, number).await;

        let (waiting, line) = wait_of(&owner, &team, &round);
        let clock = owner.parts.zone.clock_minute(at(60));
        assert_eq!(waiting, Some(Waiting::Unpause), "task {number}");
        assert_eq!(
            line,
            Some(format!("you to unpause {} (paused at {clock})", task(number))),
            "task {number}"
        );
    }
}

// Rule (#583): an open question is still an answer the human owes, though the human paused another task of the round.
#[tokio::test]
async fn a_round_with_an_open_question_waits_for_an_answer_though_the_human_paused_its_task() {
    let (mut state, team, round) = open_round();
    ran_in(&mut state, &team, &round, 1);
    ran_in(&mut state, &team, &round, 2);
    asks(&mut state, &team, 2);
    let daemon = Daemon::new(&state, None);
    daemon.clock.advance(time::Duration::seconds(60));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    control(&mut owner, Steer::Pause, 1).await;

    let (waiting, line) = wait_of(&owner, &team, &round);
    assert_eq!(waiting, Some(Waiting::For(Obligation::Human)));
    assert!(line.is_some_and(|line| line.starts_with("an answer of the human")));
}

// Rule (#583): a task paused by the harness, not by the human, waits for the human as before.
#[tokio::test]
async fn a_task_the_harness_paused_still_waits_for_the_human_as_before() {
    let (mut state, team, round) = open_round();
    ran_in(&mut state, &team, &round, 1);
    {
        let mut found = state.team_mut(&team).unwrap();
        let (_, mut member) = found.find_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Paused).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.clock.advance(time::Duration::seconds(60));
    let (owner, _sinks) = daemon.bare_owner().await;

    let (waiting, _) = wait_of(&owner, &team, &round);

    assert_eq!(waiting, Some(Waiting::For(Obligation::Human)));
}

// Rule (#583): a task the human unpaused is no longer waited for to be unpaused.
#[tokio::test]
async fn a_task_the_human_unpaused_is_not_waited_for_to_be_unpaused() {
    let (mut state, team, round) = open_round();
    ran_in(&mut state, &team, &round, 1);
    let daemon = Daemon::new(&state, None);
    daemon.clock.advance(time::Duration::seconds(60));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    control(&mut owner, Steer::Pause, 1).await;
    control(&mut owner, Steer::Unpause, 1).await;

    let (waiting, line) = wait_of(&owner, &team, &round);
    assert_ne!(waiting, Some(Waiting::Unpause));
    assert!(line.is_some_and(|line| !line.contains("unpause")));
}

// Rule (#583): a running task the human paused is paused when its run ends, and waits for the human to unpause it
// from then on.
#[tokio::test]
async fn a_running_task_the_human_paused_waits_for_the_human_to_unpause_it_once_its_run_ended() {
    let (mut state, team, round) = open_round();
    {
        let mut found = state.team_mut(&team).unwrap();
        found
            .begin_run(
                &task(1),
                NewRun {
                    id: run(11),
                    at: at(40),
                    session: None,
                    rounds: vec![round.clone()],
                },
            )
            .unwrap();
        let (_, mut member) = found.find_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.clock.advance(time::Duration::seconds(60));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.halts.insert(task(1), Halt::Pause);

    owner.interrupted(&task(1), None).await.unwrap();

    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Paused);
    let (waiting, line) = wait_of(&owner, &team, &round);
    let clock = owner.parts.zone.clock_minute(at(60));
    assert_eq!(waiting, Some(Waiting::Unpause));
    assert_eq!(line, Some(format!("you to unpause {} (paused at {clock})", task(1))));
}

// Rule (#583): the pause of the human is read back from the history when the daemon starts: after a restart the
// round still waits for the human to unpause the task, paused at the time it was paused.
#[tokio::test]
async fn a_pause_of_the_human_is_still_waited_for_after_a_restart() {
    let (mut state, team, round) = open_round();
    ran_in(&mut state, &team, &round, 1);
    let daemon = Daemon::new(&state, None);
    daemon.clock.advance(time::Duration::seconds(60));
    let started = history_of(&daemon);
    {
        let (owner, _sinks) = daemon.bare_owner().await;
        let mut owner = owner.with_history(started.history.clone());
        control(&mut owner, Steer::Pause, 1).await;
    }
    started.writer.close().unwrap();
    daemon.clock.advance(time::Duration::seconds(600));

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.load_human_pauses().await;

    let (waiting, line) = wait_of(&owner, &team, &round);
    let clock = owner.parts.zone.clock_minute(at(60));
    assert_eq!(waiting, Some(Waiting::Unpause));
    assert_eq!(line, Some(format!("you to unpause {} (paused at {clock})", task(1))));
}

// Rule (#583): only the human's last control of a task counts: a pause the human lifted before the restart is not
// taken for theirs after it, though the harness paused the task again.
#[tokio::test]
async fn a_pause_the_human_lifted_is_not_taken_for_theirs_after_a_restart() {
    let (mut state, team, round) = open_round();
    ran_in(&mut state, &team, &round, 1);
    let daemon = Daemon::new(&state, None);
    daemon.clock.advance(time::Duration::seconds(60));
    let started = history_of(&daemon);
    {
        let (owner, _sinks) = daemon.bare_owner().await;
        let mut owner = owner.with_history(started.history.clone());
        control(&mut owner, Steer::Pause, 1).await;
        control(&mut owner, Steer::Unpause, 1).await;
        owner
            .member_mut(&task(1))
            .unwrap()
            .1
            .transition(TaskStatus::Paused)
            .unwrap();
        owner.save().await.unwrap();
    }
    started.writer.close().unwrap();

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.load_human_pauses().await;

    let (waiting, _) = wait_of(&owner, &team, &round);
    assert_eq!(waiting, Some(Waiting::For(Obligation::Human)));
}

/// An open round whose member exhausted its quota, with a reset at second 100.
fn quota_paused_round() -> State {
    let (mut state, team, round) = open_round();
    {
        let mut found = state.team_mut(&team).unwrap();
        found
            .begin_run(
                &task(1),
                NewRun {
                    id: run(11),
                    at: at(40),
                    session: None,
                    rounds: vec![round],
                },
            )
            .unwrap();
        let (_, mut member) = found.find_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member
            .end_run(
                at(50),
                RunEnd::QuotaExhausted {
                    resets_at: Some(at(100)),
                },
            )
            .unwrap();
        member.transition(TaskStatus::Paused).unwrap();
    }
    state
}

#[tokio::test]
async fn a_recovered_quota_wake_does_not_lift_a_human_pause() {
    let state = quota_paused_round();
    let daemon = Daemon::new(&state, None);
    daemon.clock.advance(time::Duration::seconds(60));
    let started = history_of(&daemon);
    {
        let (owner, _sinks) = daemon.bare_owner().await;
        let mut owner = owner.with_history(started.history.clone());
        control(&mut owner, Steer::Unpause, 1).await;
        control(&mut owner, Steer::Pause, 1).await;
    }
    started.writer.close().unwrap();
    daemon.clock.advance(time::Duration::seconds(600));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.recover().await.unwrap();
    assert_eq!(owner.human_pauses.get(&task(1)), Some(&Some(at(60))));
    assert!(owner.wakes.contains_key(&task(1)));
    let runs = owner.parts.state.find_task(&task(1)).unwrap().member.runs().to_vec();

    owner.wake_due().await.unwrap();

    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Paused);
    assert_eq!(owner.parts.state.find_task(&task(1)).unwrap().member.runs(), runs);
    assert_eq!(owner.wakes.get(&task(1)), None);
    assert_eq!(owner.human_pauses.get(&task(1)), Some(&Some(at(60))));
}

#[tokio::test]
async fn a_recovered_quota_wake_queues_a_task_without_a_human_pause() {
    let state = quota_paused_round();
    let daemon = Daemon::new(&state, None);
    daemon.clock.advance(time::Duration::seconds(660));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.recover().await.unwrap();
    assert_eq!(owner.human_pauses.get(&task(1)), None);
    assert!(owner.wakes.contains_key(&task(1)));
    let runs = owner.parts.state.find_task(&task(1)).unwrap().member.runs().to_vec();

    owner.wake_due().await.unwrap();

    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Queued);
    assert_eq!(owner.parts.state.find_task(&task(1)).unwrap().member.runs(), runs);
    assert_eq!(owner.wakes.get(&task(1)), None);
}
