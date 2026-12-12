//! The round of an overdue session is kept in the renewals of its task, and a state written before it loads without it.

use agent_core::ids::{RoundId, TaskId};
use agent_core::state::State;

/// A state saved before the round of an overdue session was kept: its one renewed task has renewals and no round.
const BEFORE: &str = include_str!("fixtures/state-before-no-tool-call.json");

/// The task of `state` that has renewals.
fn renewed_task(state: &State) -> TaskId {
    state
        .teams()
        .iter()
        .flat_map(|team| team.crew().roster())
        .map(|(_, member)| member)
        .find(|member| member.renewals().is_some())
        .expect("the fixture has a renewed task")
        .task()
        .clone()
}

/// The round of the overdue session of `task` in `state`, when it has one.
fn overdue_round_of(state: &State, task: &TaskId) -> Option<RoundId> {
    state
        .find_task(task)
        .and_then(|found| found.member.renewals())
        .and_then(|renewals| renewals.overdue_round().cloned())
}

/// A round of the tests.
fn round() -> RoundId {
    "round-20261111-193001-q1w2".parse().unwrap()
}

#[test]
fn a_state_saved_before_the_round_loads_with_no_overdue_round() {
    let state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state);

    assert_eq!(overdue_round_of(&state, &task), None);
}

#[test]
fn the_overdue_round_of_a_task_is_saved_and_loaded_with_its_renewals() {
    let mut state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state);

    let marked = state.mark_overdue_round(&task, round()).unwrap();
    assert!(marked, "the renewed task records its overdue round");
    assert_eq!(overdue_round_of(&state, &task), Some(round()));

    let saved = state.to_json().unwrap();
    let loaded = State::from_json(&saved).unwrap();
    assert_eq!(overdue_round_of(&loaded, &task), Some(round()));
    assert_eq!(loaded, state);
}
