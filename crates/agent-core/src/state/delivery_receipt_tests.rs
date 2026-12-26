//! Delivery evidence survives completion and intermediate split advancement.

use super::fixtures::{at, drive, pr, round_id, team};
use super::split::{PartDefinition, SplitPlan};
use super::{ItemPhase, MergeReceipt, PhaseKind, Team};
use serde_json::json;

#[test]
fn delivery_completion_retains_observed_merge_evidence_across_split_advancement() {
    for split in [false, true] {
        let mut found = team(1);
        let item = "1.2".parse().unwrap();
        found.open_round(round_id(1), Some(item), at(1)).unwrap();
        drive(&mut found, "1.2", PhaseKind::InProgress);
        if split {
            let parts = ["Persistence", "Recognition"]
                .into_iter()
                .map(|title| PartDefinition {
                    title: title.into(),
                    delivers: "Retained evidence".into(),
                    checks: "cargo test".into(),
                    depends_on: Vec::new(),
                })
                .collect();
            found.activate_split(SplitPlan::new(item, parts).unwrap()).unwrap();
        }
        found
            .open_round(round_id(2), Some("2.1".parse().unwrap()), at(1))
            .unwrap();
        drive(&mut found, "2.1", PhaseKind::InReview);
        let receipt = MergeReceipt {
            pr: pr(7),
            head: "a".repeat(40).parse().unwrap(),
            commit: Some("b".repeat(40).parse().unwrap()),
        };
        found.deliver_round_with_pr(&round_id(1), pr(7)).unwrap();

        found
            .complete_delivery_with(&round_id(1), at(50), Some(&receipt))
            .unwrap();

        let saved = serde_json::to_value(&found).unwrap();
        assert_eq!(saved["rounds"][0]["merge_receipt"], json!(receipt));
        if split {
            assert_eq!(found.item(item).unwrap().phase(), &ItemPhase::Pending);
        } else {
            assert_eq!(found.item(item).unwrap().phase().merge_receipt(), Some(receipt));
        }
        let loaded: Team = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(serde_json::to_value(loaded).unwrap(), saved);
    }
}

#[test]
fn a_delivery_receipt_for_another_pr_is_refused_without_changing_the_team() {
    let mut found = team(1);
    found
        .open_round(round_id(1), Some("1.2".parse().unwrap()), at(1))
        .unwrap();
    drive(&mut found, "1.2", PhaseKind::InProgress);
    found
        .open_round(round_id(2), Some("2.1".parse().unwrap()), at(1))
        .unwrap();
    drive(&mut found, "2.1", PhaseKind::InReview);
    found.deliver_round_with_pr(&round_id(1), pr(7)).unwrap();
    let before = found.clone();
    let receipt = MergeReceipt {
        pr: pr(8),
        head: "a".repeat(40).parse().unwrap(),
        commit: None,
    };

    let error = found
        .complete_delivery_with(&round_id(1), at(50), Some(&receipt))
        .unwrap_err();

    assert_eq!(
        error,
        super::CompleteDeliveryError::ReceiptOfAnotherPr {
            round: round_id(1),
            claimed: pr(7).number,
            merged: pr(8).number,
        }
    );
    assert_eq!(found, before);
}

#[test]
fn an_orphan_merge_commit_is_refused_by_item_transitions_without_mutation() {
    let mut found = team(1);
    found
        .open_round(round_id(1), Some("1.2".parse().unwrap()), at(1))
        .unwrap();
    drive(&mut found, "1.2", PhaseKind::Approved);
    let before = found.clone();
    let error = found
        .item_mut("1.2".parse().unwrap())
        .unwrap()
        .advance(ItemPhase::Done {
            completion: super::Completion::Merged {
                pr: pr(7),
                at: at(50),
                merged_head: None,
                merge_commit: Some("b".repeat(40).parse().unwrap()),
            },
        })
        .unwrap_err();
    assert!(matches!(error, super::AdvanceError::MergeEvidence { .. }));
    assert_eq!(found, before);
}
