//! A security task cannot be reused as an ordinary review task.

use crate::fixtures::{investigator, member, team_state};
use agent_core::state::State;

#[test]
fn a_security_check_task_is_not_reused_for_an_ordinary_review() {
    let mut state: State = team_state();
    let team_id = state.teams()[0].id().clone();
    state
        .add_reviewer(
            &team_id,
            member(31, investigator("inv-security")).with_role(agent_core::kinds::Role::Security),
        )
        .unwrap();
    let team = state.team(&team_id).unwrap();
    assert_eq!(
        super::slot_in(team, &"inv-security".parse().unwrap()),
        Some(super::Slot::New)
    );
}

#[test]
fn a_security_investigator_can_register_for_a_new_ordinary_review() {
    let mut state: State = team_state();
    let team_id = state.teams()[0].id().clone();
    state
        .add_reviewer(
            &team_id,
            member(31, investigator("inv-security")).with_role(agent_core::kinds::Role::Security),
        )
        .unwrap();
    assert_eq!(
        super::slot_in(state.team(&team_id).unwrap(), &"inv-security".parse().unwrap()),
        Some(super::Slot::New)
    );
    assert_eq!(
        state.add_reviewer(&team_id, member(32, investigator("inv-security"))),
        Ok(())
    );
    assert_eq!(
        state
            .team(&team_id)
            .unwrap()
            .find(member(32, investigator("inv-security")).task())
            .map(|(role, _)| role),
        Some(agent_core::kinds::Role::Reviewer)
    );
}
