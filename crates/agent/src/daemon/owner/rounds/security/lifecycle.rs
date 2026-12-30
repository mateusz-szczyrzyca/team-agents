//! A finished checker remains reusable while pending verdicts keep it occupied.

use crate::daemon::owner::Settled;
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{investigator, member, task, team_id, team_state};
use agent_core::decide::investigator::occupied_investigators;
use agent_core::kinds::Role;
use agent_core::state::{SecurityCheckState, SecurityState};
use agent_core::status::TaskStatus;

#[tokio::test]
async fn a_finished_security_checker_waits_while_the_team_is_open() {
    let daemon = Daemon::new(&team_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(
        owner.reviewer_waits(Role::Security, &team_id(0), Settled::Status(TaskStatus::Done)),
        Settled::Status(TaskStatus::Waiting)
    );
}

#[test]
fn a_waiting_checker_with_a_pending_security_verdict_stays_occupied() {
    for verdict in [
        SecurityState::Running,
        SecurityState::AskingHuman {
            question: std::num::NonZeroU32::MIN,
        },
    ] {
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
                state: verdict,
                fix_passes: None,
            });
        assert!(occupied_investigators(&state).contains(&"inv-1".parse().unwrap()));
    }
}
