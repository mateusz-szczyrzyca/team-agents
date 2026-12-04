//! Compatibility and lifecycle tests for [`Member::released_to_lead`].

use super::*;
use crate::state::fixtures::{at, member, normal, run};

#[test]
fn member_without_released_to_lead_loads_as_false_and_preserves_its_shape() {
    let fixture = include_str!("../../../tests/fixtures/member-before-released-to-lead.json");
    let before: serde_json::Value = serde_json::from_str(fixture).unwrap();
    let loaded: Member = serde_json::from_str(fixture).unwrap();

    assert_eq!(loaded.status(), TaskStatus::Stopped);
    assert!(!loaded.released_to_lead());
    assert_eq!(serde_json::to_value(loaded).unwrap(), before);
}

#[test]
fn release_to_lead_sets_flag_and_begin_run_clears_it() {
    let mut m = member(1, normal("codex-1"));
    assert!(!m.released_to_lead());

    m.release_to_lead(at(10));
    assert!(m.released_to_lead());

    m.begin_run(run(1), at(20), None).unwrap();
    assert!(!m.released_to_lead());
}

#[test]
fn member_with_released_to_lead_round_trips_through_json() {
    let mut m = member(1, normal("codex-1"));
    m.transition(TaskStatus::Stopped).unwrap();
    m.release_to_lead(at(42));

    let json = serde_json::to_value(&m).unwrap();
    assert!(json.get("released_to_lead").is_some(), "{json}");
    let decoded: Member = serde_json::from_value(json).unwrap();

    assert_eq!(decoded, m);
    assert!(decoded.released_to_lead());
}

// A run that cannot begin is no run: the member stays released to its lead.
#[test]
fn a_run_refused_for_naming_a_round_twice_keeps_the_release() {
    let mut m = member(1, normal("codex-1"));
    m.release_to_lead(at(10));
    let round: crate::ids::RoundId = "round-20261128-000000-xy12".parse().unwrap();

    let refused = m.begin_run_for(run(1), at(20), None, vec![round.clone(), round]);

    assert!(matches!(refused, Err(RunError::RoundTwice { .. })), "{refused:?}");
    assert_eq!(m.runs().len(), 0);
    assert!(m.released_to_lead());
}
