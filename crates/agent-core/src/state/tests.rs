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
