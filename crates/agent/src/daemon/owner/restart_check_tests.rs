//! The restart check of the owner: a pool worker that serves a request of another team is a blocker, as a crew worker is.

use std::num::NonZeroU64;

use agent_core::decide::restart::RestartBlocker;
use agent_core::decide::wait::{Obligation, Waiting};
use agent_core::ids::RoundId;
use agent_core::protocol::{Command, Reply};
use agent_core::state::{ItemPhase, NewRun, RunEnd, State};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_runtime::agentbus::RequestId;

use super::Owner;
use super::fixture::{Daemon, pair_state};
use super::teams::Served;
use crate::fixtures::{at, task, team_id};
use crate::fixtures::{run, team_state};

#[tokio::test]
async fn a_pool_worker_serving_a_request_blocks_a_restart() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = task(9);
    owner.serving.insert(
        worker_task.clone(),
        Served {
            request: RequestId::new(NonZeroU64::MIN),
            requester: "claude-2".parse().unwrap(),
            requester_task: task(2),
            worker: "glm-1".parse().unwrap(),
            started: at(0),
            base: None,
        },
    );
    owner.pool_dispatch.run_teams.insert(worker_task, team_id(5));

    let Reply::RestartCheck { blockers } = owner.restart_check() else {
        panic!("the restart check answers with its blockers");
    };

    assert_eq!(
        blockers,
        vec![RestartBlocker::PoolWorker {
            worker: "glm-1".parse().unwrap(),
            team: team_id(5),
        }]
    );
}

/// The restart check of the owner of `state`, read as the daemon answers it.
async fn blockers_of(state: &agent_core::state::State) -> Vec<RestartBlocker> {
    let daemon = Daemon::new(state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let Reply::RestartCheck { blockers } = owner.restart_check() else {
        panic!("the restart check answers with its blockers");
    };
    blockers
}

#[tokio::test]
async fn a_running_member_is_a_run_blocker() {
    let mut state = team_state();
    {
        let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
    }

    assert_eq!(blockers_of(&state).await, vec![RestartBlocker::Run { task: task(2) }]);
}

#[tokio::test]
async fn a_running_crew_worker_is_a_pool_worker_blocker_of_its_team() {
    let mut state = team_state();
    {
        let (_, mut worker) = state.find_task_mut(&task(3)).unwrap();
        worker.transition(TaskStatus::Running).unwrap();
    }

    assert_eq!(
        blockers_of(&state).await,
        vec![RestartBlocker::PoolWorker {
            worker: "glm-1".parse().unwrap(),
            team: team_id(0),
        }]
    );
}

/// A state whose team has one round, open and idle: its lead (task 1) ended a run in it. The item of the round is in
/// progress with `claude-1` (task 2, queued) when `assigned`, and pending otherwise. Returns the state and the round's ID.
fn idle_round(assigned: bool) -> (State, RoundId) {
    let mut state = team_state();
    let round: RoundId = "round-20261111-153001-w1ai".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        let item = "1.1".parse().unwrap();
        team.open_round(round.clone(), Some(item), at(10)).unwrap();
        if assigned {
            team.advance_item(
                item,
                ItemPhase::InProgress {
                    assignee: "claude-1".parse().unwrap(),
                    branch: "agents/inv-opus/task-1-1.1".parse().unwrap(),
                },
            )
            .unwrap();
        }
        team.begin_run(
            &task(1),
            NewRun {
                id: run(1),
                at: at(20),
                session: None,
                rounds: vec![round.clone()],
            },
        )
        .unwrap();
        let (_, mut lead) = team.find_mut(&task(1)).unwrap();
        lead.transition(TaskStatus::Running).unwrap();
        lead.end_run(
            at(30),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
        lead.transition(TaskStatus::Done).unwrap();
    }
    (state, round)
}

/// A drain holds the queued task of an idle round: the round waits for a run that does not start during the restart,
/// so it is no blocker, and the restart that waits for the drain can fire.
#[tokio::test]
async fn a_drain_holds_the_queued_run_of_an_idle_round_without_blocking_the_restart() {
    let (state, _round) = idle_round(true);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.drain_for_restart(120).unwrap();
    owner.start_queued().await.unwrap();

    let Reply::RestartCheck { blockers } = owner.restart_check_with(owner.queued_runs().unwrap()) else {
        panic!("the restart check answers with its blockers");
    };

    assert_eq!(
        blockers,
        Vec::<RestartBlocker>::new(),
        "a held queued run blocks no restart"
    );
}

#[tokio::test]
async fn an_idle_round_with_a_queued_task_is_a_harness_blocker() {
    let (state, round) = idle_round(true);

    assert_eq!(
        blockers_of(&state).await,
        vec![RestartBlocker::Harness {
            round,
            obligation: Obligation::QueuedRun,
        }]
    );
}

#[tokio::test]
async fn an_idle_round_waiting_for_the_human_is_not_a_blocker() {
    let (state, round) = idle_round(false);
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let loaded = owner.parts.state.clone();
    let team = loaded.team(&team_id(0)).unwrap();
    assert_eq!(
        owner.waiting_for(team, team.round(&round).unwrap()),
        Some(Waiting::For(Obligation::Human))
    );

    assert_eq!(blockers_of(&state).await, Vec::new());
}

/// The blockers the daemon answers to `Command::RestartCheck`, through the `answer` the socket command reaches.
async fn answered_blockers(owner: &Owner) -> Vec<RestartBlocker> {
    let Reply::RestartCheck { blockers } = owner.answer(&Command::RestartCheck).await.unwrap() else {
        panic!("the restart check answers with its blockers");
    };
    blockers
}

/// The socket's restart check honours a drain: the queued run of an idle round blocks without one and no restart
/// once a drain holds it, so a drain renewed while the restart waits lets the restart fire.
#[tokio::test]
async fn the_restart_check_command_reads_the_drain_of_a_queued_run() {
    let (state, round) = idle_round(true);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(
        answered_blockers(&owner).await,
        vec![RestartBlocker::Harness {
            round: round.clone(),
            obligation: Obligation::QueuedRun,
        }],
        "without a drain the queued run blocks the restart"
    );

    owner.drain_for_restart(120).unwrap();
    owner.start_queued().await.unwrap();

    assert_eq!(
        answered_blockers(&owner).await,
        Vec::<RestartBlocker>::new(),
        "a drain-held queued run blocks no restart, as the command answers it"
    );
}
