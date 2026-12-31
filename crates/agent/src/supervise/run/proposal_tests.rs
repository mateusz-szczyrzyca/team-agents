//! Proposal socket events become queued supervisor wakes.
use super::*;

#[test]
fn a_proposal_event_becomes_a_proposal_wake() {
    let id = "P-1".parse().unwrap();
    assert_eq!(
        wake_of(&EventKind::Proposal {
            id,
            by: "alpha".parse().unwrap(),
            command: "answer".into(),
        }),
        Some(WakeEvent::Proposal {
            id: "P-1".parse().unwrap(),
            command: "answer".into(),
        })
    );
}
