//! Gate-caused fix passes retain actual approvals and survive storage.

use std::num::{NonZeroI32, NonZeroU32};

use super::*;
use crate::state::{GateOutcome, ItemPhase, Review, ReviewOutcome};
use crate::status::ReviewVerdict;

/// Fixed test time, independent of the host clock.
fn at() -> Timestamp {
    "2026-12-05T05:00:00Z".parse().unwrap()
}

/// An approved item with its real review verdicts.
fn approved() -> ItemProgress {
    serde_json::from_value(serde_json::json!({
        "id": "1.1",
        "phase": {
            "phase": "approved",
            "pr": {"number": 7, "branch": "agents/member/item", "opened_at": at()},
            "reviews": [Review {
                reviewer: "inv-one".parse().unwrap(),
                task: "task-20261205-050000-a1b2".parse().unwrap(),
                requested_at: at(),
                outcome: ReviewOutcome::Submitted { verdict: ReviewVerdict::Approve, at: at() },
            }]
        }
    }))
    .unwrap()
}

/// A failed gate at the harness-updated head.
fn failed() -> GateResult {
    GateResult {
        head: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap(),
        finished_at: at(),
        outcome: GateOutcome::Failed {
            exit_code: NonZeroI32::new(1).unwrap(),
        },
        log: "/tmp/example-gate.log".parse().unwrap(),
        check: None,
    }
}

#[test]
fn base_gate_fix_preserves_approvals_holder_and_history_through_storage() {
    let mut item = approved();
    let ItemPhase::Approved { pr, reviews } = item.phase().clone() else {
        panic!("approved fixture")
    };
    let holder = "member".parse().unwrap();
    let base = "main".parse().unwrap();
    let result = item.start_base_gate_fix(holder, base, failed(), at());
    assert!(
        matches!(result, Ok(())),
        "approved item accepts a failed base gate: {result:?}"
    );

    assert_eq!(
        item.phase(),
        &ItemPhase::Fixing {
            assignee: "member".parse().unwrap(),
            branch: pr.branch.clone(),
            pr: pr.clone(),
        }
    );
    assert_eq!(item.fix_passes(), &[super::super::FixPass { requested_by: reviews }]);
    assert_eq!(
        item.base_gate_fix_passes(),
        &[BaseGateFixPass {
            pass: NonZeroU32::new(1).unwrap(),
            requested_at: at(),
            base: "main".parse().unwrap(),
            gate: failed(),
        }]
    );
    assert_eq!(item.review_requested_fix_passes(), 0);
    assert_eq!(item.active_base_gate_fix(), item.base_gate_fix_passes().first());
    assert_eq!(
        serde_json::from_str::<ItemProgress>(&serde_json::to_string(&item).unwrap()).unwrap(),
        item
    );

    item.advance(ItemPhase::InReview {
        pr,
        reviews: Vec::new(),
    })
    .unwrap();
    assert_eq!(item.active_base_gate_fix(), None);
    assert_eq!(item.base_gate_fix_passes().len(), 1);
    assert_eq!(
        serde_json::from_value::<ItemProgress>(serde_json::to_value(&item).unwrap()).unwrap(),
        item
    );
}

#[test]
fn base_gate_fix_rejects_nonapproval_and_successful_gate_without_mutation() {
    let mut pending = ItemProgress::new("1.1".parse().unwrap(), crate::task_list::ItemMark::Open);
    let before = pending.clone();
    let result = pending.start_base_gate_fix("member".parse().unwrap(), "main".parse().unwrap(), failed(), at());
    assert!(matches!(
        result,
        Err(StartBaseGateFixError::Transition(InvalidAdvance {
            from: PhaseKind::Pending,
            to: PhaseKind::Fixing,
            ..
        }))
    ));
    assert_eq!(pending, before);

    let mut item = approved();
    let before = item.clone();
    let mut gate = failed();
    gate.outcome = GateOutcome::Passed;
    let head = gate.head.clone();
    let result = item.start_base_gate_fix("member".parse().unwrap(), "main".parse().unwrap(), gate, at());
    assert!(matches!(result, Err(StartBaseGateFixError::PassedGate { head: actual }) if actual == head));
    assert_eq!(item, before);
}

#[test]
fn base_gate_fix_refuses_invalid_stored_causes_and_keeps_ordinary_review_rules() {
    let mut item = approved();
    item.start_base_gate_fix("member".parse().unwrap(), "main".parse().unwrap(), failed(), at())
        .unwrap();
    let original = serde_json::to_value(&item).unwrap();
    for case in [
        "missing_pass",
        "zero_pass",
        "past_history",
        "duplicate",
        "passed_gate",
        "request_changes",
        "duplicate_reviewer",
    ] {
        let mut wire = original.clone();
        match case {
            "missing_pass" => wire["base_gate_fix_passes"] = serde_json::json!([]),
            "zero_pass" => wire["base_gate_fix_passes"][0]["pass"] = serde_json::json!(0),
            "past_history" => wire["base_gate_fix_passes"][0]["pass"] = serde_json::json!(2),
            "duplicate" => wire["base_gate_fix_passes"]
                .as_array_mut()
                .unwrap()
                .push(original["base_gate_fix_passes"][0].clone()),
            "passed_gate" => wire["base_gate_fix_passes"][0]["gate"]["outcome"] = serde_json::json!({"kind":"passed"}),
            "request_changes" => {
                wire["fix_passes"][0]["requested_by"][0]["outcome"]["verdict"] = serde_json::json!("REQUEST_CHANGES");
            }
            "duplicate_reviewer" => wire["fix_passes"][0]["requested_by"]
                .as_array_mut()
                .unwrap()
                .push(original["fix_passes"][0]["requested_by"][0].clone()),
            _ => panic!("unknown case"),
        }
        let result = serde_json::from_value::<ItemProgress>(wire);
        assert!(
            matches!(result, Err(ref error) if error.classify() == serde_json::error::Category::Data),
            "invalid stored cause {case}: {result:?}"
        );
    }
}

#[test]
fn base_gate_fix_timeout_and_later_review_fix_keep_separate_budgets_and_numbering() {
    let mut item = approved();
    let mut gate = failed();
    gate.outcome = GateOutcome::TimedOut;
    item.start_base_gate_fix("member".parse().unwrap(), "main".parse().unwrap(), gate.clone(), at())
        .unwrap();
    let ItemPhase::Approved { pr, mut reviews } = approved().phase().clone() else {
        panic!("approved fixture")
    };
    reviews[0].outcome = super::super::ReviewOutcome::Submitted {
        verdict: crate::status::ReviewVerdict::RequestChanges,
        at: at(),
    };
    item.advance(ItemPhase::InReview {
        pr: pr.clone(),
        reviews,
    })
    .unwrap();
    item.advance(ItemPhase::Fixing {
        assignee: "member".parse().unwrap(),
        branch: pr.branch.clone(),
        pr,
    })
    .unwrap();
    assert_eq!(item.fix_passes().len(), 2);
    assert_eq!(item.review_requested_fix_passes(), 1);
    assert_eq!(item.base_gate_fix_passes()[0].gate, gate);
    assert_eq!(item.active_base_gate_fix(), None);
    assert_eq!(
        serde_json::from_value::<ItemProgress>(serde_json::to_value(&item).unwrap()).unwrap(),
        item
    );
}

#[test]
fn base_gate_fix_numbers_checked_passes_and_preserves_numeric_failures() {
    assert_eq!(super::number_pass(0).unwrap(), NonZeroU32::new(1).unwrap());
    assert_eq!(super::number_pass(1).unwrap(), NonZeroU32::new(2).unwrap());
    let last = usize::try_from(u32::MAX).unwrap();
    assert!(
        matches!(super::number_pass(last), Err(StartBaseGateFixError::PassLimit { count, source: None }) if count == last)
    );
    if usize::BITS > u32::BITS {
        assert!(matches!(
            super::number_pass(usize::MAX),
            Err(StartBaseGateFixError::PassLimit {
                count: usize::MAX,
                source: Some(_)
            })
        ));
    }
}

#[test]
fn base_gate_fix_second_pass_keeps_order_and_rejects_reversed_storage() {
    let mut item = approved();
    let ItemPhase::Approved { pr, reviews } = item.phase().clone() else {
        panic!("approved fixture")
    };
    item.start_base_gate_fix("member".parse().unwrap(), "main".parse().unwrap(), failed(), at())
        .unwrap();
    item.advance(ItemPhase::InReview {
        pr: pr.clone(),
        reviews: reviews.clone(),
    })
    .unwrap();
    item.advance(ItemPhase::Approved { pr, reviews }).unwrap();
    item.start_base_gate_fix("member".parse().unwrap(), "main".parse().unwrap(), failed(), at())
        .unwrap();
    assert_eq!(
        item.base_gate_fix_passes()
            .iter()
            .map(|cause| cause.pass.get())
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(item.review_requested_fix_passes(), 0);
    assert_eq!(item.active_base_gate_fix(), item.base_gate_fix_passes().get(1));
    let mut wire = serde_json::to_value(&item).unwrap();
    assert_eq!(serde_json::from_value::<ItemProgress>(wire.clone()).unwrap(), item);
    wire["base_gate_fix_passes"].as_array_mut().unwrap().reverse();
    let error = serde_json::from_value::<ItemProgress>(wire).unwrap_err();
    assert_eq!(error.classify(), serde_json::error::Category::Data);
}
