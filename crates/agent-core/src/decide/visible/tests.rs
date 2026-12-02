//! The four rows of the rule that no run goes on outside an open round except the coordinator's.

use super::*;

#[test]
fn run_permit_stops_only_a_task_that_is_not_the_coordinator_and_is_in_no_open_round() {
    for (role, in_open_round, expected) in [
        (RunRole::Coordinator, true, RunPermit::Allowed),
        (RunRole::Coordinator, false, RunPermit::Allowed),
        (RunRole::Other, true, RunPermit::Allowed),
        (RunRole::Other, false, RunPermit::OutsideRound),
    ] {
        assert_eq!(
            run_permit(role, in_open_round),
            expected,
            "{role:?}, in an open round: {in_open_round}"
        );
    }
}
