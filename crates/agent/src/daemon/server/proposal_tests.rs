//! Proposal delivery is filtered with the authenticated subscription identity.
use super::*;

#[test]
fn a_proposal_wakes_the_others_only() {
    let event = EventKind::Proposal {
        id: "P-1".parse().unwrap(),
        by: "alpha".parse().unwrap(),
        command: "answer".into(),
    };
    for (name, expected) in [(Some("alpha"), false), (Some("beta"), true), (None, true)] {
        let (_, events) = broadcast::channel(1);
        let subscription = Subscription {
            supervisor: name.map(|name| name.parse().unwrap()),
            team: None,
            events,
            format: ReplyFormat::Resources,
        };
        assert_eq!(subscription.wants(&event), expected, "{name:?}");
    }
    assert_eq!(
        serde_json::to_value(event).unwrap(),
        serde_json::json!({"kind":"proposal", "id":"P-1", "by":"alpha", "command":"answer"})
    );
}
