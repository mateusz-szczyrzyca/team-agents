//! The persisted investigation deliveries: what the state records, what it writes and what an older state loads as.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::path::PathBuf;

use serde_json::json;

use super::fixtures::{agent, task, team_id};
use super::{ChecksRecord, DeliveryNotice, PendingInvestigationDelivery, State};
use super::{StageCheckOutcome, StartHold};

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
fn a_state_without_decided_by_loads_and_saves_byte_for_byte() {
    let before = include_str!("../../tests/fixtures/state-before-decided-by.json");
    let state = State::from_json(before).unwrap();
    let task: crate::ids::TaskId = "task-20261111-153001-k3x9".parse().unwrap();
    let found = state.find_task(&task).unwrap();
    assert_eq!(
        found.member.questions()[0].state(),
        &super::QuestionState::Answered {
            at: "2026-11-11T15:32:00Z".parse().unwrap(),
            via: super::AnsweredVia::SavedFile,
            by: None,
        }
    );
    assert_eq!(state.to_json().unwrap(), before);
}

#[test]
fn a_state_with_a_supervisor_decider_loads_and_saves_byte_for_byte() {
    let before = include_str!("../../tests/fixtures/state-decided-by.json");
    let state = State::from_json(before).unwrap();
    let task: crate::ids::TaskId = "task-20261111-153001-k3x9".parse().unwrap();
    let found = state.find_task(&task).unwrap();
    assert_eq!(
        found.member.questions()[0].state(),
        &super::QuestionState::Answered {
            at: "2026-11-11T15:32:00Z".parse().unwrap(),
            via: super::AnsweredVia::SavedFile,
            by: Some(crate::decide::control::DecidedBy::Supervisor {
                name: "alpha".parse().unwrap(),
            }),
        }
    );
    assert_eq!(state.to_json().unwrap(), before);
}

#[test]
fn a_checks_record_without_allowed_by_loads_and_saves_byte_for_byte() {
    let before = include_str!("../../tests/fixtures/checks-before-decided-by.json");
    let record: ChecksRecord = serde_json::from_str(before).unwrap();
    let item: crate::ids::ItemId = "1.1".parse().unwrap();
    let held = record.items.get(&item).unwrap();
    assert!(held.allowed.contains(&crate::decide::checks::Subject::NoTests));
    assert!(held.allowed_by.is_empty(), "{:?}", held.allowed_by);
    assert_eq!(serde_json::to_string_pretty(&record).unwrap(), before);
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

#[test]
fn a_state_without_start_holds_loads_and_saves_byte_for_byte() {
    let before = include_str!("../../tests/fixtures/state-before-start-hold.json");
    let state = State::from_json(before).unwrap();
    assert!(state.teams().iter().all(|team| team.start_hold().is_none()));
    assert_eq!(state.to_json().unwrap(), before);
}

#[test]
fn a_state_without_follow_up_of_loads_and_saves_byte_for_byte() {
    let before = include_str!("../../tests/fixtures/state-before-follow-up.json");
    let state = State::from_json(before).unwrap();
    assert!(state.teams().iter().all(|team| team.follow_up_of().is_none()));
    assert_eq!(state.to_json().unwrap(), before);
}

#[test]
fn a_legacy_follow_up_without_a_key_loads_and_saves_byte_for_byte() {
    let before = include_str!("../../tests/fixtures/state-before-follow-up-key.json");
    let state = State::from_json(before).unwrap();
    let team = &state.teams()[0];
    assert_eq!(
        team.follow_up_of().map(crate::ids::TeamId::as_str),
        Some("team-20261111-150000-c3d4")
    );
    assert!(team.follow_up_key().is_none());
    assert_eq!(state.to_json().unwrap(), before);
}

#[test]
fn a_team_started_by_a_follow_up_keeps_the_team_it_follows_up() {
    let before = include_str!("../../tests/fixtures/state-before-follow-up.json");
    let mut value: serde_json::Value = serde_json::from_str(before).unwrap();
    value["teams"][0]["follow_up_of"] = json!("team-20261111-150000-c3d4");
    let state = State::from_json(&value.to_string()).unwrap();
    let source = state.teams()[0].follow_up_of().map(crate::ids::TeamId::as_str);
    assert_eq!(source, Some("team-20261111-150000-c3d4"));
    let saved: serde_json::Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();
    assert_eq!(saved["teams"][0]["follow_up_of"], json!("team-20261111-150000-c3d4"));
}

#[test]
fn a_state_before_follow_up_started_loads_with_none_and_saves_without_the_key() {
    let before = include_str!("../../tests/fixtures/state-before-follow-up-key.json");
    let state = State::from_json(before).unwrap();
    assert!(state.teams().iter().all(|team| team.follow_up_started().is_empty()));
    let saved = state.to_json().unwrap();
    assert!(
        !saved.contains("follow_up_started"),
        "a team that started none is saved without the key: {saved}"
    );
    assert_eq!(saved, before);
}

/// A start hold as `state.json` writes it, with the given checks and the timestamps of its hold and its next try.
fn start_hold_json(checks: &serde_json::Value, since: &str, next_try: &str) -> serde_json::Value {
    json!({
        "checks": checks,
        "commit": "26b65de7e4076596768ca96b48a7f94799c93874",
        "since": since,
        "next_try": next_try,
    })
}

#[test]
fn a_start_hold_with_a_failed_check_is_read() {
    let hold = start_hold_json(
        &json!([{"name": "board", "outcome": "failed"}]),
        "2026-11-11T15:30:00Z",
        "2026-11-11T15:40:00Z",
    );

    let read: StartHold = serde_json::from_value(hold).unwrap();

    assert_eq!(read.checks.len(), 1);
    assert_eq!(read.checks[0].outcome, StageCheckOutcome::Failed);
}

#[test]
fn a_start_hold_that_lists_a_passed_check_is_refused_when_read() {
    let hold = start_hold_json(
        &json!([{"name": "board", "outcome": "passed"}]),
        "2026-11-11T15:30:00Z",
        "2026-11-11T15:40:00Z",
    );

    let err = serde_json::from_value::<StartHold>(hold).expect_err("a passed check holds nothing");

    assert!(err.to_string().contains("passed"), "{err}");
}

#[test]
fn a_start_hold_without_checks_is_refused_when_read() {
    let hold = start_hold_json(&json!([]), "2026-11-11T15:30:00Z", "2026-11-11T15:40:00Z");

    let err = serde_json::from_value::<StartHold>(hold).expect_err("a hold names its checks");

    assert!(err.to_string().contains("no failed check"), "{err}");
}

#[test]
fn a_start_hold_retried_before_it_was_held_is_refused_when_read() {
    let hold = start_hold_json(
        &json!([{"name": "board", "outcome": "failed"}]),
        "2026-11-11T15:30:00Z",
        "2026-11-11T15:20:00Z",
    );

    let err = serde_json::from_value::<StartHold>(hold).expect_err("a retry follows the hold");

    assert!(err.to_string().contains("before"), "{err}");
}
