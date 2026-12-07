//! Seeded identities remain obligations even before a first plan snapshot exists.

use super::*;
use crate::plan::parse_plan;
use crate::state::SeededStep;

/// The two obligations the harness wrote from the task file.
fn seeded() -> PlanKeeping {
    let mut keeping = PlanKeeping::default();
    keeping.record_seeded_steps(vec![
        SeededStep {
            id: "1.1".parse().unwrap(),
            title: "Write żółć".into(),
        },
        SeededStep {
            id: "1.2".parse().unwrap(),
            title: "Write keys".into(),
        },
    ]);
    keeping
}

/// Judge a completed run with no earlier plan snapshots and no requirement ties.
fn verdict(text: &str, keeping: &PlanKeeping) -> PlanVerdict {
    let read = PlanRead::Parsed(parse_plan(text).unwrap());
    decide_plan_for_item(
        PlanFacts {
            role: Role::Member,
            end: &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
            read: &read,
            earlier: &[],
            keeping: Some(keeping),
            policy: &Policy::default(),
        },
        None,
        None,
    )
}

#[test]
fn dropped_seeded_worker_step_sends_back_before_any_snapshot() {
    assert_eq!(
        verdict("1. Work\n[x] 1.1 Write żółć\n", &seeded()),
        PlanVerdict::SendBack(PlanReason::WorkerStepDropped("1.2".parse().unwrap()))
    );
}

#[test]
fn renamed_or_renumbered_seeded_worker_step_is_dropped() {
    for text in [
        "1. Work\n[x] 1.1 Write żółć\n[x] 1.2 Another title\n",
        "1. Work\n[x] 1.1 Write żółć\n[x] 1.3 Write keys\n",
    ] {
        assert_eq!(
            verdict(text, &seeded()),
            PlanVerdict::SendBack(PlanReason::WorkerStepDropped("1.2".parse().unwrap()))
        );
    }
}

#[test]
fn kept_worker_steps_use_the_existing_completion_policy() {
    for (mark, expected) in [
        ("x", PlanVerdict::Accept),
        ("-", PlanVerdict::Accept),
        (
            " ",
            PlanVerdict::SendBack(PlanReason::Unfinished {
                steps: vec!["1.2".parse().unwrap()],
            }),
        ),
        (
            ">",
            PlanVerdict::SendBack(PlanReason::Unfinished {
                steps: vec!["1.2".parse().unwrap()],
            }),
        ),
    ] {
        let text = format!("1. Work\n[x] 1.1 Write żółć\n[{mark}] 1.2 Write keys\n    Not required by the owner.\n");
        assert_eq!(verdict(&text, &seeded()), expected);
    }
}

#[test]
fn item_without_seeded_worker_steps_has_no_retention_obligation() {
    assert_eq!(
        verdict("1. Work\n[x] 1.3 Own work\n", &PlanKeeping::default()),
        PlanVerdict::Accept
    );
}

#[test]
fn worker_step_drop_reason_round_trips_with_seeded_state() {
    let reason = PlanReason::WorkerStepDropped("1.2".parse().unwrap());
    let text = serde_json::to_value(&reason).unwrap();
    assert_eq!(text, serde_json::json!({"kind": "worker_step_dropped", "step": "1.2"}));
    assert_eq!(serde_json::from_value::<PlanReason>(text).unwrap(), reason);
    let keeping = seeded();
    assert_eq!(
        serde_json::from_str::<PlanKeeping>(&serde_json::to_string(&keeping).unwrap()).unwrap(),
        keeping
    );
}

#[test]
fn pre_worker_retention_reason_fixture_keeps_loading() {
    let reason: PlanReason = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/plan-reason-before-worker-retention.json"
    ))
    .unwrap();
    assert_eq!(
        reason,
        PlanReason::LostStep {
            steps: vec!["1.2".parse().unwrap()]
        }
    );
}
