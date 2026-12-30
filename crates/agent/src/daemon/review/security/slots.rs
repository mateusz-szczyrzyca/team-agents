//! Security task slots stay distinct from ordinary reviews and reuse only idle checkers.

use crate::fixtures::{investigator, member, task, team_id, team_state};
use agent_core::kinds::Role;
use agent_core::state::{SecurityCheckState, SecurityState, State};
use agent_core::status::TaskStatus;

/// One checker in the requested legal task status.
fn checker(status: TaskStatus) -> State {
    let mut state = team_state();
    state
        .add_reviewer(
            &team_id(0),
            member(31, investigator("inv-security")).with_role(Role::Security),
        )
        .unwrap();
    if status != TaskStatus::Queued {
        let (_, mut member) = state.find_task_mut(&task(31)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        if status != TaskStatus::Running {
            member.transition(status).unwrap();
        }
    }
    state
}

/// Records a verdict owned by the fixture's checker.
fn record(state: &mut State, verdict: SecurityState) {
    state
        .team_mut(&team_id(0))
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .set_security_check(SecurityCheckState {
            tip: "0123456789012345678901234567890123456789".parse().unwrap(),
            task: Some(task(31)),
            agent: Some("inv-security".parse().unwrap()),
            state: verdict,
            fix_passes: None,
        });
}

#[test]
fn security_investigator_with_no_task_gets_new_slot() {
    let state = team_state();
    assert_eq!(
        super::security_slot_in(state.team(&team_id(0)).unwrap(), &"inv-security".parse().unwrap()),
        Some(super::Slot::New)
    );
}

#[test]
fn security_investigator_with_ordinary_review_task_gets_new_slot() {
    let mut state = team_state();
    state
        .add_reviewer(&team_id(0), member(32, investigator("inv-security")))
        .unwrap();
    assert_eq!(
        super::security_slot_in(state.team(&team_id(0)).unwrap(), &"inv-security".parse().unwrap()),
        Some(super::Slot::New)
    );
}

#[test]
fn waiting_security_task_returns_task_slot() {
    let state = checker(TaskStatus::Waiting);
    assert_eq!(
        super::security_slot_in(state.team(&team_id(0)).unwrap(), &"inv-security".parse().unwrap()),
        Some(super::Slot::Task(task(31)))
    );
}

#[test]
fn queued_running_paused_stopped_failed_questions_done_security_returns_none() {
    for status in [
        TaskStatus::Queued,
        TaskStatus::Running,
        TaskStatus::Paused,
        TaskStatus::Stopped,
        TaskStatus::Failed,
        TaskStatus::Questions,
        TaskStatus::Done,
    ] {
        let state = checker(status);
        assert_eq!(
            super::security_slot_in(state.team(&team_id(0)).unwrap(), &"inv-security".parse().unwrap()),
            None,
            "{status:?}"
        );
    }
}

#[test]
fn waiting_security_check_state_running_or_asking_human_returns_none() {
    for verdict in [
        SecurityState::Running,
        SecurityState::AskingHuman {
            question: std::num::NonZeroU32::MIN,
        },
    ] {
        let mut state = checker(TaskStatus::Waiting);
        record(&mut state, verdict);
        assert_eq!(
            super::security_slot_in(state.team(&team_id(0)).unwrap(), &"inv-security".parse().unwrap()),
            None
        );
    }
}

#[test]
fn passed_waiting_check_may_reuse() {
    let mut state = checker(TaskStatus::Waiting);
    record(&mut state, SecurityState::Passed);
    assert_eq!(
        super::security_slot_in(state.team(&team_id(0)).unwrap(), &"inv-security".parse().unwrap()),
        Some(super::Slot::Task(task(31)))
    );
}
