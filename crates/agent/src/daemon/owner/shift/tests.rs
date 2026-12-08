//! Shift preflight and the gate grace boundary, using the owner's manual clock and real gate queue.

use super::super::fixture::{Daemon, pair_state};
use super::*;
use crate::daemon::gate::GateQueue;
use crate::fixtures::{at, run, solo_state, task, team_id};
use agent_core::protocol::{GateRequest, Reply};
use agent_core::state::{NewRun, State};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// A lead with an open pull request and an active run starting at zero.
fn due(mut state: State) -> State {
    let mut team = state.team_mut(&team_id(0)).unwrap();
    let round = "round-20261115-090000-shft".parse().unwrap();
    let item = "1.1".parse().unwrap();
    let has_item = team.item(item).is_some();
    if has_item {
        team.open_round(round, Some(item), at(0)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/item-1-1".parse().unwrap(),
            },
        )
        .unwrap();
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: crate::fixtures::pr(1),
                reviews: Vec::new(),
            },
        )
        .unwrap();
    }
    team.begin_run(
        &task(1),
        NewRun {
            id: run(1),
            at: at(0),
            session: None,
            rounds: if has_item {
                vec!["round-20261115-090000-shft".parse().unwrap()]
            } else {
                Vec::new()
            },
        },
    )
    .unwrap();
    team.find_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    state
}

#[tokio::test]
async fn shift_cancels_the_gate_at_fifteen_minutes_but_not_before() {
    let mut state = due(solo_state());
    let mut lead = state.find_task_mut(&task(1)).unwrap().1;
    lead.end_run(at(7200), agent_core::state::RunEnd::Stopped).unwrap();
    lead.transition(TaskStatus::Queued).unwrap();
    let daemon = Daemon::new(&state, None);
    daemon.configure("[limits]\nlead_shift_minutes = 120\n[replacement]\nagents = [\"claude-1\", \"claude-2\"]");
    let (owner, _sinks) = daemon.bare_owner().await;
    let (queue, mut jobs) = GateQueue::new();
    let mut owner = owner.with_gate(queue);
    let (reply, _answer) = oneshot::channel::<Result<Reply, agent_core::protocol::Failure>>();
    owner.gate_request(GateRequest { task: task(1) }, reply);
    let gate = jobs.recv().await.unwrap();
    daemon.clock.advance(time::Duration::minutes(120));
    owner.check_lead_shifts().await.unwrap();
    daemon.clock.advance(time::Duration::minutes(14));
    owner.check_lead_shifts().await.unwrap();
    assert!(!gate.cancel.is_cancelled());
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.agent().name(),
        "claude-1"
    );
    daemon.clock.advance(time::Duration::minutes(1));
    owner.check_lead_shifts().await.unwrap();
    assert!(
        gate.cancel.is_cancelled(),
        "the shift must halt the gate at the grace limit"
    );
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.agent().name(),
        "claude-2"
    );
}

#[tokio::test]
async fn paused_member_refuses_the_trade_before_the_lead_is_halted() {
    let mut state = due(pair_state());
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Paused)
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let running = CancellationToken::new();
    owner.cancels.insert(task(1), running.clone());
    owner
        .execute_team_shift(&team_id(0), &task(1), &"claude-2".parse().unwrap(), at(7200))
        .await
        .unwrap();
    assert!(!running.is_cancelled(), "a refused trade must preserve the active lead");
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.status(),
        TaskStatus::Running
    );
}

#[tokio::test]
async fn refused_solo_shift_keeps_the_owner_alive_and_the_lead_running() {
    let mut state = due(solo_state());
    state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(3, crate::fixtures::investigator("inv-1")),
        )
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let running = CancellationToken::new();
    owner.cancels.insert(task(1), running.clone());
    owner
        .execute_solo_shift(&team_id(0), &task(1), &"inv-1".parse().unwrap(), at(7200))
        .await
        .unwrap();
    assert!(!running.is_cancelled());
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.agent().name(),
        "claude-1"
    );
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.status(),
        TaskStatus::Running
    );
}

#[tokio::test]
async fn post_halt_solo_refusal_keeps_the_owner_alive_and_requeues_the_lead() {
    let state = due(solo_state());
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let interrupted = CancellationToken::new();
    owner.cancels.insert(task(1), interrupted.clone());
    owner.halt(&task(1), Halt::Stop);
    // Settle the interrupted run before a replacement becomes a reviewer. This is
    // the boundary after the initial preflight, which cannot cover this refusal.
    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .end_run(at(7200), agent_core::state::RunEnd::Stopped)
        .unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    owner.settle_halted(&[task(1)]).await.unwrap();
    assert!(interrupted.is_cancelled());
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.status(),
        TaskStatus::Stopped
    );
    owner
        .parts
        .state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(3, crate::fixtures::investigator("inv-1")),
        )
        .unwrap();

    let completion = owner
        .complete_solo_shift(&team_id(0), &task(1), &"inv-1".parse().unwrap(), at(7200), true)
        .await;
    assert!(
        completion.is_ok(),
        "a post-halt refusal must not end the owner loop: {completion:?}"
    );
    let lead = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(lead.agent().name(), "claude-1");
    assert_eq!(lead.status(), TaskStatus::Queued);
    assert!(lead.current_run().is_none());
    // The same owner can service its next tick after the refused handover.
    owner.check_lead_shifts().await.unwrap();
}

#[tokio::test]
async fn lead_shift_records_its_stop_cause_in_run_ended() {
    let daemon = Daemon::new(&crate::fixtures::solo_state(), None);
    daemon.scenario(1, "busy");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let log = super::super::stop_log::StopLog::default();
    let _capture = log.subscribe();
    owner.start_queued().await.unwrap();
    let now = agent_core::state::Timestamp::now(&owner.parts.clock).unwrap();

    owner
        .execute_solo_shift(&team_id(0), &task(1), &"claude-2".parse().unwrap(), now)
        .await
        .unwrap();

    assert_eq!(log.causes(), vec!["lead_shift"]);
}

#[tokio::test]
async fn team_lead_shift_records_its_stop_cause_in_run_ended() {
    let mut state = pair_state();
    {
        let mut member = state.find_task_mut(&task(2)).unwrap().1;
        member.transition(TaskStatus::Running).unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.scenario(1, "busy");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let log = super::super::stop_log::StopLog::default();
    let _capture = log.subscribe();
    owner.start_queued().await.unwrap();
    assert_eq!(owner.in_flight.len(), 1);
    let now = agent_core::state::Timestamp::now(&owner.parts.clock).unwrap();

    owner
        .execute_team_shift(&team_id(0), &task(1), &"claude-2".parse().unwrap(), now)
        .await
        .unwrap();

    assert_eq!(log.causes(), vec!["lead_shift"]);
}
