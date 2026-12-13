//! The round of an overdue session is stored on its member, next to its renewals, and a state written before it loads without it.

use agent_core::ids::{RoundId, TaskId};
use agent_core::state::{RoundCut, State};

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
    assert_eq!(overdue_round_of(&state, &task), Some(round.clone()));

    let saved = state.to_json().unwrap();
    let loaded = State::from_json(&saved).unwrap();
    assert_eq!(overdue_round_of(&loaded, &task), Some(round.clone()));
    assert_eq!(loaded, state);
}

/// A state of `BEFORE` whose renewed task has no renewals: it was never started anew.
fn state_without_renewals() -> Result<(State, TaskId), Box<dyn std::error::Error>> {
    let mut json: serde_json::Value = serde_json::from_str(BEFORE)?;
    let member = json
        .pointer_mut("/teams/0/crew/member")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("the state has no member in its first team")?;
    let task: TaskId = member
        .get("task")
        .and_then(serde_json::Value::as_str)
        .ok_or("the member has no task")?
        .parse()?;
    member.remove("renewals");
    Ok((State::from_json(&json.to_string())?, task))
}

#[test]
fn the_overdue_session_keeps_the_minutes_and_the_limit_of_its_cut() {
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
fn recording_refuses_a_task_with_no_renewals() -> Result<(), Box<dyn std::error::Error>> {
    use agent_core::state::RenewTaskError;

    let (mut state, task) = state_without_renewals()?;
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();

    let refused = state.record_overdue_cut(
        &task,
        round,
        RoundCut {
            minutes: 130,
            limit: 120,
        },
    );
    assert!(matches!(refused, Err(RenewTaskError::NoRenewals { task: refused_task }) if refused_task == task));
    Ok(())
}

#[test]
fn recording_refuses_a_task_that_is_not_in_the_state() {
    use agent_core::state::RenewTaskError;

    let mut state = State::from_json(BEFORE).unwrap();
    let unknown: TaskId = "task-20261212-000000-zzzz".parse().unwrap();
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();

    let refused = state.record_overdue_cut(
        &unknown,
        round,
        RoundCut {
            minutes: 130,
            limit: 120,
        },
    );
    assert!(matches!(refused, Err(RenewTaskError::NoTask { task }) if task == unknown));
}

#[test]
fn recording_refuses_a_worker_which_is_never_started_in_a_new_session() {
    use agent_core::state::RenewTaskError;

    // The renewed task becomes a worker of a team; its coordinator is another task.
    let mut json: serde_json::Value = serde_json::from_str(BEFORE).unwrap();
    let solo = json["teams"][0]["crew"]["member"].clone();
    let task: TaskId = solo["task"].as_str().unwrap().parse().unwrap();
    let mut coordinator = solo.clone();
    coordinator["task"] = "task-20261212-000001-aaaa".into();
    coordinator["agent"] = serde_json::json!({"tier": "normal", "name": "codex-2"});
    coordinator.as_object_mut().unwrap().remove("renewals");
    let mut item_member = coordinator.clone();
    item_member["task"] = "task-20261212-000002-bbbb".into();
    item_member["agent"] = serde_json::json!({"tier": "normal", "name": "codex-3"});
    let mut worker = solo;
    worker["agent"] = serde_json::json!({"tier": "worker", "name": "glm-1"});
    json["teams"][0]["crew"] = serde_json::json!({
        "kind": "team",
        "coordinator": coordinator,
        "members": [item_member],
        "workers": [worker],
    });
    let mut state = State::from_json(&json.to_string()).unwrap();
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();

    let refused = state.record_overdue_cut(
        &task,
        round,
        RoundCut {
            minutes: 130,
            limit: 120,
        },
    );
    assert!(matches!(refused, Err(RenewTaskError::Role { task: refused_task, .. }) if refused_task == task));
}

/// A state written before the overdue session was kept: a renewed task, and no `overdue_round` in its member.
const BEFORE_OVERDUE_ROUND: &str = include_str!("fixtures/state-before-overdue-round.json");

#[test]
fn a_state_written_before_the_overdue_session_loads_and_is_saved_without_it() {
    let state = State::from_json(BEFORE_OVERDUE_ROUND).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");
    assert_eq!(overdue_round_of(&state, &task), None);

    let saved = state.to_json().unwrap();
    assert!(
        !saved.contains("overdue_round"),
        "a task with no overdue session is saved as before"
    );
}

#[test]
fn a_replacement_handed_over_in_the_same_second_ends_the_overdue_session() {
    use agent_core::decide::ladder::Trouble;
    use agent_core::ids::AgentName;
    use agent_core::state::Participant;
    use std::str::FromStr;

    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();
    let mut state = State::from_json(BEFORE).unwrap();
    let task = renewed_task(&state).expect("the fixture has a renewed task");
    // The cut's session and the replacement's both begin at the start of the task's last run: the same second.
    let started = state
        .find_task(&task)
        .unwrap()
        .member
        .runs()
        .last()
        .expect("the fixture's task has a run")
        .started_at();
    state
        .begin_holder_session(&task, Trouble::RoundOverdue, started)
        .unwrap();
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

    let replacement = Participant::Normal(AgentName::from_str("claude-9").unwrap());
    state.hand_over_task(&task, replacement, started).unwrap();
    state
        .begin_holder_session(&task, Trouble::RoundOverdue, started)
        .unwrap();

    let member = &state.find_task(&task).unwrap().member;
    assert_eq!(
        member.overdue_session(),
        None,
        "a replacement began a session after the cut"
    );
    assert_eq!(
        member.overdue_round(),
        Some(&round),
        "the round stays spent for the allowance"
    );
}

/// Sets `key` of the JSON object `member` to `value`; a fixture's member is always an object.
fn with_field(
    mut member: serde_json::Value,
    key: &str,
    value: serde_json::Value,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    member
        .as_object_mut()
        .ok_or("a member of the fixture is not an object")?
        .insert(key.to_owned(), value);
    Ok(member)
}

/// A state of `BEFORE` whose renewed task is among the reviewers of its team, as an investigator when `investigator`
/// is true, or as a reviewer otherwise. Its coordinator and its item member are other tasks.
fn state_with_the_task_among_reviewers(investigator: bool) -> Result<(State, TaskId), Box<dyn std::error::Error>> {
    let mut json: serde_json::Value = serde_json::from_str(BEFORE)?;
    let solo = json
        .pointer("/teams/0/crew/member")
        .ok_or("the state has no member in its first team")?
        .clone();
    let task: TaskId = solo
        .get("task")
        .and_then(serde_json::Value::as_str)
        .ok_or("the member has no task")?
        .parse()?;
    let coordinator = with_field(solo.clone(), "task", "task-20261212-000001-aaaa".into())?;
    let mut coordinator = with_field(
        coordinator,
        "agent",
        serde_json::json!({"tier": "normal", "name": "codex-2"}),
    )?;
    coordinator
        .as_object_mut()
        .ok_or("the coordinator is not an object")?
        .remove("renewals");
    let item_member = with_field(coordinator.clone(), "task", "task-20261212-000002-bbbb".into())?;
    let item_member = with_field(
        item_member,
        "agent",
        serde_json::json!({"tier": "normal", "name": "codex-4"}),
    )?;
    let mut reviewer = with_field(
        solo,
        "agent",
        serde_json::json!({"tier": "investigator", "name": "codex-3"}),
    )?;
    if investigator {
        reviewer = with_field(reviewer, "role", "investigator".into())?;
    }
    let crew = serde_json::json!({
        "kind": "team",
        "coordinator": coordinator,
        "members": [item_member],
        "workers": [],
    });
    let team = json
        .pointer_mut("/teams/0")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("the state has no first team")?;
    team.insert("crew".to_owned(), crew);
    team.insert("reviewers".to_owned(), serde_json::json!([reviewer]));
    Ok((State::from_json(&json.to_string())?, task))
}

#[test]
fn recording_refuses_a_reviewer_which_is_never_started_in_a_new_session() -> Result<(), Box<dyn std::error::Error>> {
    use agent_core::kinds::Role;
    use agent_core::state::RenewTaskError;

    let (mut state, task) = state_with_the_task_among_reviewers(false)?;
    let round: RoundId = "round-20261111-193001-q1w2".parse()?;

    let refused = state.record_overdue_cut(
        &task,
        round,
        RoundCut {
            minutes: 130,
            limit: 120,
        },
    );
    assert!(matches!(
        refused,
        Err(RenewTaskError::Role { task: refused_task, role: Role::Reviewer }) if refused_task == task
    ));
    Ok(())
}

#[test]
fn recording_refuses_an_investigator_which_is_never_started_in_a_new_session() -> Result<(), Box<dyn std::error::Error>>
{
    use agent_core::kinds::Role;
    use agent_core::state::RenewTaskError;

    let (mut state, task) = state_with_the_task_among_reviewers(true)?;
    let round: RoundId = "round-20261111-193001-q1w2".parse()?;

    let refused = state.record_overdue_cut(
        &task,
        round,
        RoundCut {
            minutes: 130,
            limit: 120,
        },
    );
    assert!(matches!(
        refused,
        Err(RenewTaskError::Role { task: refused_task, role: Role::Investigator }) if refused_task == task
    ));
    Ok(())
}
