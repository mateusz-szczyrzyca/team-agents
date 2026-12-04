//! Assignment activates the item before deciding whether its abandoned round may reopen.

use agent_core::ids::RoundId;
use agent_core::protocol::EventKind;
use agent_core::state::{ItemPhase, RoundEnd};

use super::{Assigned, Look};
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{at, solo_state, task, team_id};

#[tokio::test]
async fn activating_a_pending_assignment_reopens_its_abandoned_round() {
    let mut state = solo_state();
    let team = team_id(0);
    let item = "1.1".parse().unwrap();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    state.open_round(&team, round.clone(), Some(item), at(1)).unwrap();
    state.close_round(&round, at(2), RoundEnd::Abandoned).unwrap();
    assert!(matches!(
        state.team(&team).unwrap().item(item).unwrap().phase(),
        ItemPhase::Pending
    ));
    let assigned = Assigned {
        item,
        task: task(1),
        agent: "claude-1".parse().unwrap(),
        branch: "agents/work".parse().unwrap(),
    };
    let daemon = Daemon::new(&state, None);
    daemon.clock.advance(time::Duration::seconds(3));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut look = Look::default();

    let resumed = std::collections::BTreeSet::new();
    let activated = owner
        .activate_assignment(&team, &assigned, &mut look, &resumed)
        .unwrap();

    assert_eq!(activated, round);
    let found = owner.parts.state.team(&team).unwrap();
    assert!(matches!(
        found.item(item).unwrap().phase(),
        ItemPhase::InProgress { .. }
    ));
    assert!(found.round(&round).unwrap().is_open());
    assert_eq!(found.round(&round).unwrap().opened_at(), at(1));
    assert_eq!(found.rounds().len(), 1);
    assert!(look.changed);
    assert_eq!(
        look.events,
        vec![EventKind::RoundOpened {
            team,
            round,
            item: Some(item)
        }]
    );
}
