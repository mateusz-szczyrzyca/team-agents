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
