//! The overdue session of a member is moved to the session the human granted with one more session: the marker keeps the
//! round and the cut and takes the start of that session, so that its briefing still says the round is overdue. A state
//! written before the marker existed loads without it.

use agent_core::decide::ladder::Trouble;
use agent_core::ids::{RoundId, TaskId};
use agent_core::state::{RenewTaskError, RoundCut, State};

/// A state saved before the overdue session of a member was kept: its one renewed task has renewals and no such session.
const BEFORE: &str = include_str!("fixtures/state-before-no-tool-call.json");

/// The task of `state` that has renewals.
fn renewed_task(state: &State) -> Option<TaskId> {
    state
        .teams()
        .iter()
        .flat_map(|team| team.crew().roster())
        .map(|(_, member)| member)
        .find(|member| member.renewals().is_some())
        .map(|member| member.task().clone())
}

#[test]
fn a_state_saved_before_the_marker_loads_with_no_overdue_session() {
    let state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");
    assert!(state.find_task(&task).unwrap().member.overdue_session().is_none());
}

#[test]
fn renewing_the_overdue_session_moves_its_start_to_the_new_session() {
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();
    let mut state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");
    state
        .record_overdue_cut(
            &task,
            round.clone(),
            RoundCut {
                minutes: 130,
                limit: 120,
            },
        )
        .unwrap();
    let new_session = "2026-12-13T08:00:00Z".parse().unwrap();
    assert!(
        state
            .begin_holder_session(&task, Trouble::RoundOverdue, new_session)
            .unwrap()
    );

    let renewed = state.renew_overdue_marker(&task).unwrap();

    assert!(renewed, "a task with an overdue session keeps it for the new session");
    let member = &state.find_task(&task).unwrap().member;
    let session = member.overdue_session().expect("the new session is the overdue one");
    assert_eq!(session.round(), &round);
    assert_eq!((session.minutes(), session.limit()), (130, 120));
    assert_eq!(session.at(), new_session);
    assert_eq!(
        member.renewals().map(agent_core::state::Renewals::at),
        Some(new_session)
    );
}

#[test]
fn renewing_without_an_overdue_session_keeps_nothing() {
    let mut state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");

    assert!(!state.renew_overdue_marker(&task).unwrap());
}

#[test]
fn renewing_an_unknown_task_is_an_error() {
    let mut state = State::from_json(BEFORE).unwrap();
    let unknown: TaskId = "task-20261111-000000-zzzz".parse().unwrap();

    let error = state.renew_overdue_marker(&unknown).unwrap_err();

    assert!(matches!(error, RenewTaskError::NoTask { task } if task == unknown));
}
