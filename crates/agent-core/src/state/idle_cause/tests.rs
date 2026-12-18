//! Tests for [`IdleCause`] serialization, display, and human-readable text.

use super::IdleCause;
use crate::state::StopCause;

const ALL_CAUSES: &[(IdleCause, &str, &str)] = &[
    (IdleCause::Stopped(StopCause::Human), "human", "by the human"),
    (
        IdleCause::Stopped(StopCause::OutsideRound),
        "outside_round",
        "by the harness: outside an open round",
    ),
    (
        IdleCause::Stopped(StopCause::RoundOverdue),
        "round_overdue",
        "by the harness: round overdue",
    ),
    (
        IdleCause::Stopped(StopCause::CommitCut),
        "commit_cut",
        "by the harness: cut, did not commit",
    ),
    (
        IdleCause::Stopped(StopCause::LeadShift),
        "lead_shift",
        "by the harness: lead shift",
    ),
    (IdleCause::Stopped(StopCause::Swap), "swap", "by the harness: swapped"),
    (
        IdleCause::Stopped(StopCause::SilentOpinion),
        "silent_opinion",
        "by the harness: replaced, silent opinion",
    ),
    (
        IdleCause::Stopped(StopCause::Investigation),
        "investigation",
        "by the harness: investigation ended",
    ),
    (IdleCause::NoReview, "no_review", "no review to do"),
    (IdleCause::WorkToLead, "work_to_lead", "its work went to the lead"),
    (IdleCause::HungToLead, "hung_to_lead", "it hung, the lead takes over"),
    (
        IdleCause::Sleeping,
        "sleeping",
        "its run slept: for messages or a worker",
    ),
    (IdleCause::ItemInFlight, "item_in_flight", "its item is in flight"),
    (IdleCause::NextReview, "next_review", "for the next review"),
    (IdleCause::ForAnItem, "for_an_item", "for an item"),
];

#[test]
fn idle_cause_text_matches_every_variant() {
    for &(cause, _, expected_text) in ALL_CAUSES {
        assert_eq!(cause.text(), expected_text, "text mismatch for {cause:?}");
    }
}

#[test]
fn idle_cause_serde_and_as_str_round_trip_every_variant() {
    for &(cause, expected_name, _) in ALL_CAUSES {
        assert_eq!(cause.as_str(), expected_name);
        assert_eq!(cause.to_string(), expected_name);

        let json = serde_json::to_string(&cause).expect("serialize IdleCause");
        assert_eq!(json, format!("\"{expected_name}\""));

        let parsed: IdleCause = serde_json::from_str(&json).expect("deserialize IdleCause");
        assert_eq!(parsed, cause);
    }
}

#[test]
fn idle_cause_rejects_unknown_or_non_string_values() {
    for bad in ["\"nonsense\"", "\"\"", "\"Human\"", "{\"stopped\":\"human\"}", "42"] {
        let err = serde_json::from_str::<IdleCause>(bad).expect_err("expected deserialization error");
        assert_eq!(err.classify(), serde_json::error::Category::Data, "for {bad}: {err}");
    }
}

#[test]
fn worker_seconds_idle_cause_has_its_text_and_round_trips_through_serde() {
    let cause = IdleCause::Stopped(StopCause::WorkerSeconds);

    assert_eq!(cause.as_str(), "worker_seconds");
    assert_eq!(cause.to_string(), "worker_seconds");
    assert_eq!(cause.text(), "by the harness: worker run past its seconds");
    let json = serde_json::to_string(&cause).expect("serialize IdleCause");
    assert_eq!(json, "\"worker_seconds\"");
    let parsed: IdleCause = serde_json::from_str(&json).expect("deserialize IdleCause");
    assert_eq!(parsed, cause);
}
