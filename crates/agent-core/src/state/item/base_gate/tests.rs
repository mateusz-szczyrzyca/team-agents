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
