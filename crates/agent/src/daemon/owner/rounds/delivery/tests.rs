//! Unit tests for delivery claim verification across publication modes.

use agent_core::config::PublicationMode;
use agent_core::ids::{ItemId, RoundId};
use agent_core::state::{Crew, ItemPhase, MergeMode, NewRun, State, TaskListText, Team, TeamMembers};
use agent_core::status::TaskStatus;

use super::*;
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{LIST, at, investigator, member, normal, pr, repo, run, task, team_id, worker};

fn state_for_mode(mode: PublicationMode) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-opus")),
        members: vec![member(2, normal("claude-1"))],
        workers: vec![member(3, worker("glm-1"))],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST.to_owned()).unwrap(),
        crew,
    );
    team.record_publication(mode);
    let mut state = State::new();
    state.insert_team(team).unwrap();
    let round: RoundId = "round-20261205-010000-dlv1".parse().unwrap();
    let item: ItemId = "1.1".parse().unwrap();
    {
        let mut found = state.team_mut(&team_id(0)).unwrap();
        found.open_round(round.clone(), Some(item), at(10)).unwrap();
        found
            .advance_item(
                item,
                ItemPhase::InProgress {
                    assignee: "claude-1".parse().unwrap(),
                    branch: "agents/claude-1/task-2-1.1".parse().unwrap(),
                },
            )
            .unwrap();
        found
            .begin_run(
                &task(1),
                NewRun {
                    id: run(1),
                    at: at(11),
                    session: None,
                    rounds: vec![round],
                },
            )
            .unwrap();
        let (_, mut lead) = found.find_mut(&task(1)).unwrap();
        lead.transition(TaskStatus::Running).unwrap();
    }
    state
}

#[tokio::test]
async fn check_delivery_claim_refuses_per_item_team() {
    let state = state_for_mode(PublicationMode::PerItem);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let err = owner
        .check_delivery_claim(&task(1), &team_id(0), pr(1).number)
        .await
        .expect_err("delivery claims are refused on a PerItem team");

    assert!(matches!(err, ClaimError::PerItemTeam), "got {err:?}");
    assert_eq!(
        error_chain(&err),
        "this team publishes each item from its own branch; nothing is delivered through another pull request"
    );
}

#[tokio::test]
async fn check_delivery_claim_keeps_existing_result_for_integration_team() {
    let state = state_for_mode(PublicationMode::Integration);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let err = owner
        .check_delivery_claim(&task(1), &team_id(0), pr(1).number)
        .await
        .expect_err("unknown PR is refused on an Integration team");

    assert!(
        matches!(
            err,
            ClaimError::Team(agent_core::state::DeliverRoundError::NoTeamPr { number }) if number == pr(1).number
        ),
        "got {err:?}"
    );
}
