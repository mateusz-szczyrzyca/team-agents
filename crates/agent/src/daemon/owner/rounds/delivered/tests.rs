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

#[tokio::test]
async fn failed_holders_is_empty_for_per_item_team() {
    use crate::fixtures::{LIST, investigator, member, normal, repo, worker};
    use agent_core::config::PublicationMode;
    use agent_core::state::{Crew, MergeMode, State, TaskListText, Team, TeamMembers};

    for (mode, expected_len) in [(PublicationMode::Integration, 1), (PublicationMode::PerItem, 0)] {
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
        let item: ItemId = "1.1".parse().unwrap();
        let round: RoundId = "round-20261205-010000-fh01".parse().unwrap();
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
            let (_, mut member) = found.find_mut(&task(2)).unwrap();
            member.transition(TaskStatus::Stopped).unwrap();
        }
        let daemon = Daemon::new(&state, None);
        let (owner, _sinks) = daemon.bare_owner().await;
        let holders = owner.failed_holders(&team_id(0));
        assert_eq!(holders.len(), expected_len, "mode {mode:?}");
    }
}

#[tokio::test]
async fn a_member_stopped_with_its_round_overdue_question_open_is_not_failed_holder() {
    use crate::fixtures::{LIST, investigator, member, normal, repo, worker};
    use agent_core::config::PublicationMode;
    use agent_core::state::{Crew, IdleCause, MergeMode, Question, State, StopCause, TaskListText, Team, TeamMembers};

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
    team.record_publication(PublicationMode::Integration);
    let mut state = State::new();
    state.insert_team(team).unwrap();
    let item: ItemId = "1.1".parse().unwrap();
    let round: RoundId = "round-20261205-010000-fh01".parse().unwrap();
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
        let (_, mut member) = found.find_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Stopped).unwrap();
        member.set_idle(Some(IdleCause::Stopped(StopCause::RoundOverdue)));
        member
            .ask_question(Question::new(
                std::num::NonZeroU32::new(1).unwrap(),
                "/example/tasks/questions-1.md".parse().unwrap(),
                at(20),
            ))
            .unwrap();
    }
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    assert!(owner.failed_holders(&team_id(0)).is_empty());
}

/// An integration team of one member with unmerged work on item 1.1, the member stopped for `cause`. The member has no
/// question recorded: the state a second round overdue leaves when its question cannot be written.
fn integration_member_stopped_for(cause: StopCause) -> agent_core::state::State {
    use crate::fixtures::{LIST, investigator, member, normal, repo, worker};
    use agent_core::config::PublicationMode;
    use agent_core::state::{Crew, IdleCause, MergeMode, State, TaskListText, Team, TeamMembers};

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
    team.record_publication(PublicationMode::Integration);
    let mut state = State::new();
    state.insert_team(team).unwrap();
    let item: ItemId = "1.1".parse().unwrap();
    let round: RoundId = "round-20261205-010000-fh01".parse().unwrap();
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
        let (_, mut member) = found.find_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Stopped).unwrap();
        member.set_idle(Some(IdleCause::Stopped(cause)));
    }
    state
}

#[tokio::test]
async fn a_member_stopped_with_its_round_overdue_question_unwritten_is_not_failed_holder() {
    let state = integration_member_stopped_for(StopCause::RoundOverdue);
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    assert!(owner.failed_holders(&team_id(0)).is_empty());
}

#[tokio::test]
async fn a_member_stopped_for_another_cause_with_unmerged_work_is_a_failed_holder() {
    let state = integration_member_stopped_for(StopCause::Human);
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let holders = owner.failed_holders(&team_id(0));
    assert_eq!(holders.len(), 1);
    assert_eq!(holders[0].task, task(2));
}
