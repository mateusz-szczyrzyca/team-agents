//! Tests for closing a failed member as taken over by its lead (`release_member`).

use agent_core::decide::wait::Waiting;
use agent_core::state::{ItemPhase, NewRun, RunEnd};
use agent_core::status::TaskStatus;

use super::*;
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{at, run, task, team_id, team_state};

#[tokio::test]
async fn release_member_marks_released_to_lead_and_stops_holding_the_round() {
    let mut state = team_state();
    let item: ItemId = "1.1".parse().unwrap();
    let round: RoundId = "round-20261119-090000-rls1".parse().unwrap();
    {
        let mut found = state.team_mut(&team_id(0)).unwrap();
        found.open_round(round.clone(), Some(item), at(10)).unwrap();
        found
            .advance_item(
                item,
                ItemPhase::InProgress {
                    assignee: "claude-2".parse().unwrap(),
                    branch: "agents/claude-2/task-2-1.1".parse().unwrap(),
                },
            )
            .unwrap();
        found
            .begin_run(
                &task(2),
                NewRun {
                    id: run(2),
                    at: at(20),
                    session: None,
                    rounds: vec![round.clone()],
                },
            )
            .unwrap();
        let (_, mut member) = found.find_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.end_run(at(30), RunEnd::NoStatus { exit_code: Some(1) }).unwrap();
        member.transition(TaskStatus::Failed).unwrap();
    }

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let holder = FailedHolder {
        task: task(2),
        agent: "claude-2".parse().unwrap(),
        status: TaskStatus::Failed,
        item,
        round: Some(round.clone()),
        branches: Vec::new(),
    };

    owner.release_member(&team_id(0), &holder).await.unwrap();

    let found_member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(found_member.status(), TaskStatus::Stopped);
    assert!(found_member.released_to_lead());

    let found_team = owner.parts.state.team(&team_id(0)).unwrap();
    let found_round = found_team.round(&round).unwrap();
    assert_eq!(Owner::stopped_task(found_team, found_round), None);
    assert_ne!(owner.waiting_for(found_team, found_round), Some(Waiting::Resume));
    let line = owner.wait_line(found_team, found_round);
    assert!(
        !line.as_deref().is_some_and(|text| text.contains(task(2).as_str())),
        "{line:?}"
    );
}
