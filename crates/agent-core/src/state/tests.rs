//! The persisted investigation deliveries: what the state records, what it writes and what an older state loads as.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::path::PathBuf;

use serde_json::json;

use super::fixtures::{agent, task, team_id};
use super::{DeliveryNotice, PendingInvestigationDelivery, State};

/// A delivery of the answer of an investigation.
fn delivery() -> PendingInvestigationDelivery {
    PendingInvestigationDelivery {
        team: team_id(1),
        id: NonZeroU32::new(7).unwrap(),
        from_task: task(2),
        from_agent: agent("codex-1"),
        investigator: agent("inv-opus"),
        notice: DeliveryNotice::Answer {
            file: PathBuf::from("/tmp/answer.md"),
        },
    }
}

/// A delivery of the failure of an investigation.
fn failed_delivery() -> PendingInvestigationDelivery {
    PendingInvestigationDelivery {
        notice: DeliveryNotice::Failed {
            reason: "the investigator gave up".to_owned(),
        },
        ..delivery()
    }
}

#[test]
fn a_new_state_has_no_pending_investigation_deliveries() {
    let state = State::new();

    assert!(state.pending_investigation_deliveries().is_empty());
}

#[test]
fn a_pending_investigation_delivery_is_recorded_and_read() {
    let mut state = State::new();
    let delivery = delivery();

    state.record_pending_investigation_delivery(delivery.clone());

    assert_eq!(state.pending_investigation_deliveries(), &BTreeSet::from([delivery]));
}

#[test]
fn a_pending_investigation_delivery_is_removed_when_the_bus_took_it() {
    let mut state = State::new();
    let delivery = delivery();
    state.record_pending_investigation_delivery(delivery.clone());

    let removed = state.remove_pending_investigation_delivery(&delivery);

    assert!(removed, "the delivery that was recorded must be removed");
    assert!(state.pending_investigation_deliveries().is_empty());
}

#[test]
fn a_delivery_that_was_never_recorded_is_not_removed() {
    let mut state = State::new();

    assert!(!state.remove_pending_investigation_delivery(&delivery()));
}

#[test]
fn pending_investigation_deliveries_are_written_and_read_again() {
    let mut state = State::new();
    state.record_pending_investigation_delivery(delivery());

    let text = state.to_json().unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();

    assert_eq!(
        value["pending_investigation_deliveries"],
        json!([{
            "team": "team-20261111-153001-t5m8",
            "id": 7,
            "from_task": "task-20261111-153002-k3x9",
            "from_agent": "codex-1",
            "investigator": "inv-opus",
            "notice": { "kind": "answer", "file": "/tmp/answer.md" },
        }])
    );
    assert_eq!(
        State::from_json(&text).unwrap().pending_investigation_deliveries(),
        state.pending_investigation_deliveries()
    );
}

#[test]
fn a_failed_investigation_is_written_with_its_reason() {
    let mut state = State::new();
    state.record_pending_investigation_delivery(failed_delivery());

    let text = state.to_json().unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();

    assert_eq!(
        value["pending_investigation_deliveries"],
        json!([{
            "team": "team-20261111-153001-t5m8",
            "id": 7,
            "from_task": "task-20261111-153002-k3x9",
            "from_agent": "codex-1",
            "investigator": "inv-opus",
            "notice": { "kind": "failed", "reason": "the investigator gave up" },
        }])
    );
}

#[test]
fn states_with_different_pending_investigation_deliveries_are_not_equal() {
    let mut state = State::new();
    let mut other = State::new();
    state.record_pending_investigation_delivery(delivery());
    other.record_pending_investigation_delivery(failed_delivery());

    assert_ne!(state, other);
}

#[test]
fn a_state_written_before_the_deliveries_existed_loads_with_an_empty_set() {
    const OLD_FIXTURE: &str = include_str!("../../tests/fixtures/state-before-investigation-deliveries.json");

    let state = State::from_json(OLD_FIXTURE).unwrap();

    assert!(
        state.pending_investigation_deliveries().is_empty(),
        "a state written before the deliveries existed must load without any"
    );
}

#[test]
fn pending_investigation_answer_and_failure_round_trip_together() {
    let mut state = State::new();
    let answer = delivery();
    let failure = PendingInvestigationDelivery {
        id: NonZeroU32::new(8).unwrap(),
        ..failed_delivery()
    };
    state.record_pending_investigation_delivery(answer.clone());
    state.record_pending_investigation_delivery(failure.clone());

    let loaded = State::from_json(&state.to_json().unwrap()).unwrap();

    assert_eq!(
        loaded.pending_investigation_deliveries(),
        &BTreeSet::from([answer, failure])
    );
}

#[test]
fn a_state_without_acceptance_loads_and_saves_byte_for_byte() {
    let before = include_str!("../../tests/fixtures/state-before-acceptance.json");
    let state = State::from_json(before).unwrap();
    let team: crate::ids::TeamId = "team-20261111-153000-a1b2".parse().unwrap();
    assert!(state.team(&team).is_some(), "the team in the fixture loads");
    assert_eq!(state.to_json().unwrap(), before);
}

#[test]
fn a_human_accepted_team_reads_and_writes_its_acceptance() {
    let acceptance = super::Acceptance::Accepted {
        at: super::fixtures::at(10),
        by: super::AcceptanceBy::Human,
    };
    let json = serde_json::to_value(&acceptance).unwrap();
    assert_eq!(
        json,
        json!({"state": "accepted", "at": "2026-11-11T19:15:10Z", "by": "human"})
    );
    assert_eq!(serde_json::from_value::<super::Acceptance>(json).unwrap(), acceptance);
}

#[test]
fn human_acceptance_is_written_with_the_human_marker() {
    let acceptance = super::Acceptance::Accepted {
        at: super::fixtures::at(10),
        by: super::AcceptanceBy::Human,
    };
    let json = serde_json::to_value(&acceptance).unwrap();
    assert_eq!(json["by"], serde_json::json!("human"));
}

#[test]
fn outage_recording_keeps_the_newest_fifty_intervals_in_order() {
    let mut state = State::new();
    let expected: Vec<_> = (0..55)
        .map(|n| super::Outage {
            from: super::fixtures::at(n * 2),
            to: super::fixtures::at(n * 2 + 1),
        })
        .collect();
    for outage in &expected {
        state.record_outage(*outage);
    }
    assert_eq!(state.outages(), &expected[5..]);
    let text = state.to_json().unwrap();
    assert_eq!(State::from_json(&text).unwrap(), state);
    assert_eq!(State::from_json(&text).unwrap().outages(), &expected[5..]);
    assert_ne!(state, State::new());
}

#[test]
fn outage_recording_ignores_empty_and_reversed_intervals() {
    let mut state = State::new();
    let valid = super::Outage {
        from: super::fixtures::at(1),
        to: super::fixtures::at(2),
    };
    state.record_outage(valid);
    for to in [super::fixtures::at(1), super::fixtures::at(0)] {
        state.record_outage(super::Outage { from: valid.from, to });
    }
    assert_eq!(state.outages(), &[valid]);
}

#[test]
fn outage_free_legacy_state_loads_and_saves_byte_for_byte() {
    let before = include_str!("../../tests/fixtures/state-before-outages.json");
    let state = State::from_json(before).unwrap();
    assert_eq!(state.outages(), &[]);
    assert_eq!(state.to_json().unwrap(), before);
}

#[test]
fn outage_rejects_unknown_persisted_fields() {
    let value = json!({
        "from": "2026-12-08T01:00:00Z",
        "to": "2026-12-08T02:00:00Z",
        "unexpected": true,
    });
    let result = serde_json::from_value::<super::Outage>(value);
    assert!(matches!(result, Err(error) if error.is_data()));
}
