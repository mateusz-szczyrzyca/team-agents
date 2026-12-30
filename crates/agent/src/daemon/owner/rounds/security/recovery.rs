//! Recovery of security checks after a restart of the daemon: a launch that never started is woken again, a checker
//! that already reported is not requeued.

use crate::daemon::owner::fixture::Daemon;
use crate::daemon::owner::rounds::Look;
use crate::fixtures::{investigator, member, task, team_id, team_state};
use agent_core::kinds::Role;
use agent_core::state::{SecurityCheckState, SecurityState};
use agent_core::status::TaskStatus;

#[tokio::test]
async fn a_running_check_is_released_again_after_a_restart() {
    let mut state = team_state();
    state
        .add_reviewer(&team_id(0), member(20, investigator("inv-1")).with_role(Role::Security))
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .set_security_check(SecurityCheckState {
            tip: "0123456789012345678901234567890123456789".parse().unwrap(),
            task: Some(task(20)),
            agent: Some("inv-1".parse().unwrap()),
            state: SecurityState::Running,
            fix_passes: None,
        });
    let daemon = Daemon::new(&state, None);
    daemon.configure("\n[security]\ncheck = \"always\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.resume_security_checks(&team_id(0), &mut Look::default()).unwrap();
    assert!(
        owner.reasons.contains_key(&task(20)),
        "the launched check must recover its release reason"
    );
}

#[tokio::test]
async fn a_waiting_checker_of_a_running_check_is_not_requeued() {
    let mut state = team_state();
    state
        .add_reviewer(&team_id(0), member(20, investigator("inv-1")).with_role(Role::Security))
        .unwrap();
    {
        let (_, mut checker) = state.find_task_mut(&task(20)).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
        checker.transition(TaskStatus::Waiting).unwrap();
    }
    state
        .team_mut(&team_id(0))
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .set_security_check(SecurityCheckState {
            tip: "0123456789012345678901234567890123456789".parse().unwrap(),
            task: Some(task(20)),
            agent: Some("inv-1".parse().unwrap()),
            state: SecurityState::Running,
            fix_passes: None,
        });
    let daemon = Daemon::new(&state, None);
    daemon.configure("\n[security]\ncheck = \"always\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.resume_security_checks(&team_id(0), &mut Look::default()).unwrap();
    let (_, checker) = owner.parts.state.team(&team_id(0)).unwrap().find(&task(20)).unwrap();
    assert_eq!(checker.status(), TaskStatus::Waiting);
    assert!(
        !owner.reasons.contains_key(&task(20)),
        "a checker that already reported must not be woken again"
    );
}
