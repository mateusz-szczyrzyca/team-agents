//! The round of an overdue session is kept in the renewals of its task, and a state written before it loads without it.

use agent_core::ids::{RoundId, TaskId};
use agent_core::state::State;

/// A state saved before the round of an overdue session was kept: its one renewed task has renewals and no round.
const BEFORE: &str = include_str!("fixtures/state-before-no-tool-call.json");

/// The task of `state` that has renewals, when it has one.
fn renewed_task(state: &State) -> Option<TaskId> {
    state
        .teams()
        .iter()
        .flat_map(|team| team.crew().roster())
        .map(|(_, member)| member)
        .find(|member| member.renewals().is_some())
        .map(|member| member.task().clone())
}

/// The round of the overdue session of `task` in `state`, when it has one.
fn overdue_round_of(state: &State, task: &TaskId) -> Option<RoundId> {
    state
        .find_task(task)
        .and_then(|found| found.member.overdue_round().cloned())
}

#[test]
fn a_state_saved_before_the_round_loads_with_no_overdue_round() {
    let state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");
    assert_eq!(overdue_round_of(&state, &task), None);
}

#[test]
fn the_overdue_round_of_a_task_is_saved_and_loaded_with_its_renewals() {
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();
    let mut state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");

    let marked = state.mark_overdue_round(&task, round.clone()).unwrap();
    assert!(marked, "the renewed task records its overdue round");
    assert_eq!(overdue_round_of(&state, &task), Some(round.clone()));

    let saved = state.to_json().unwrap();
    let loaded = State::from_json(&saved).unwrap();
    assert_eq!(overdue_round_of(&loaded, &task), Some(round.clone()));
    assert_eq!(loaded, state);
}

/// A state of `BEFORE` whose renewed task has no renewals: it was never started anew.
fn state_without_renewals() -> (State, TaskId) {
    let mut json: serde_json::Value = serde_json::from_str(BEFORE).unwrap();
    let member = json["teams"][0]["crew"]["member"].as_object_mut().unwrap();
    let task = member["task"].as_str().unwrap().parse().unwrap();
    member.remove("renewals");
    (State::from_json(&json.to_string()).unwrap(), task)
}

#[test]
fn the_overdue_session_keeps_the_minutes_and_the_limit_of_its_cut() {
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();
    let mut state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");

    let recorded = state.record_overdue_round(&task, round.clone(), 130, 120).unwrap();
    assert!(recorded, "the renewed task records its overdue session");
    let session = state.find_task(&task).unwrap().member.overdue_session().cloned();
    let session = session.expect("the session the cut began is pending");
    assert_eq!(
        (session.round(), session.minutes(), session.limit()),
        (&round, 130, 120)
    );

    let loaded = State::from_json(&state.to_json().unwrap()).unwrap();
    let again = loaded.find_task(&task).unwrap().member.overdue_session().cloned();
    assert_eq!(again, Some(session));
}

#[test]
fn the_overdue_session_is_no_longer_pending_once_another_session_begins() {
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();
    let mut state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");
    state.record_overdue_round(&task, round.clone(), 130, 120).unwrap();

    let later: agent_core::state::Timestamp = "2030-01-01T00:00:00Z".parse().unwrap();
    state
        .begin_holder_session(&task, agent_core::decide::ladder::Trouble::RoundOverdue, later)
        .unwrap();

    let member = &state.find_task(&task).unwrap().member;
    assert_eq!(member.overdue_session(), None, "another session began after the cut");
    assert_eq!(
        member.overdue_round(),
        Some(&round),
        "the round stays recorded for the second cut"
    );
}

#[test]
fn recording_refuses_a_task_with_no_renewals() {
    use agent_core::state::RenewTaskError;

    let (mut state, task) = state_without_renewals();
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();

    let refused = state.record_overdue_round(&task, round, 130, 120);
    assert!(matches!(refused, Err(RenewTaskError::NoRenewals { task: refused_task }) if refused_task == task));
}

#[test]
fn recording_refuses_a_task_that_is_not_in_the_state() {
    use agent_core::state::RenewTaskError;

    let mut state = State::from_json(BEFORE).unwrap();
    let unknown: TaskId = "task-20261212-000000-zzzz".parse().unwrap();
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();

    let refused = state.record_overdue_round(&unknown, round, 130, 120);
    assert!(matches!(refused, Err(RenewTaskError::NoTask { task }) if task == unknown));
}
