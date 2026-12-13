//! The question by which the human is asked about an overdue member is kept with its renewals, and a state written before it
//! loads without it.

use std::num::NonZeroU32;

use agent_core::ids::TaskId;
use agent_core::state::State;

/// A state saved before the question about an overdue member was kept: its one renewed task has renewals and no such question.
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

/// The number of the question about an overdue member of `task` in `state`, when there is one.
fn question_of(state: &State, task: &TaskId) -> Option<NonZeroU32> {
    state
        .find_task(task)
        .and_then(|found| found.member.round_overdue_question())
}

#[test]
fn a_state_saved_before_the_question_loads_with_none() {
    let state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");
    assert_eq!(question_of(&state, &task), None);
}

#[test]
fn the_question_of_an_overdue_member_is_saved_and_loaded_with_its_renewals() {
    let mut state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");
    let question = NonZeroU32::new(2).unwrap();

    let recorded = state.record_round_overdue_question(&task, question).unwrap();
    assert!(recorded, "a task with renewals keeps the question");
    assert_eq!(question_of(&state, &task), Some(question));

    let saved = state.to_json().unwrap();
    let loaded = State::from_json(&saved).unwrap();
    assert_eq!(question_of(&loaded, &task), Some(question));
    assert_eq!(loaded, state);
}
