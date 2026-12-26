//! Durable merge evidence, including intermediate split rounds and legacy states.

use super::fixtures::{at, drive, pr, review, round_id, task, team};
use super::split::{PartDefinition, SplitPlan};
use super::{AdvanceError, CommitId, InvalidAdvance, ItemPhase, PhaseKind, ReviewOutcome, RoundEnd, Team};
use crate::status::ReviewVerdict;
use serde_json::{Value, json};

#[test]
fn a_merged_item_and_closed_round_retain_the_final_head_and_merge_commit() {
    for reported in [true, false] {
        let mut found = team(1);
        let parent = "1.2".parse().unwrap();
        found.open_round(round_id(1), Some(parent), at(1)).unwrap();
        drive(&mut found, "1.2", PhaseKind::Done);
        let head: CommitId = "a".repeat(40).parse().unwrap();
        let commit: CommitId = "b".repeat(40).parse().unwrap();
        found
            .item_mut(parent)
            .unwrap()
            .record_merge(&head, reported.then_some(&commit))
            .unwrap();
        found.close_round(&round_id(1), at(70), RoundEnd::Merged).unwrap();

        let saved = serde_json::to_value(&found).unwrap();
        let item = saved["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "1.2")
            .unwrap();
        assert_eq!(item["phase"]["completion"]["merged_head"], json!(head));
        let mut receipt = json!({"pr": pr(7), "head": head});
        if reported {
            receipt["commit"] = json!(commit);
            assert_eq!(item["phase"]["completion"]["merge_commit"], json!(commit));
        } else {
            assert_eq!(item["phase"]["completion"].get("merge_commit"), None);
        }
        assert_eq!(saved["rounds"][0]["merge_receipt"], receipt);
        let loaded: Team = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(serde_json::to_value(loaded).unwrap(), saved);
    }
}

#[test]
fn an_intermediate_split_round_retains_evidence_after_the_parent_returns_to_pending() {
    let mut found = team(1);
    let parent = "1.2".parse().unwrap();
    found.open_round(round_id(1), Some(parent), at(1)).unwrap();
    drive(&mut found, "1.2", PhaseKind::InProgress);
    let parts = ["Receipt persistence", "Squash recognition"]
        .into_iter()
        .map(|title| PartDefinition {
            title: title.into(),
            delivers: "A durable résumé of merged work".into(),
            checks: "cargo test".into(),
            depends_on: Vec::new(),
        })
        .collect();
    found.activate_split(SplitPlan::new(parent, parts).unwrap()).unwrap();
    let head: CommitId = "a".repeat(40).parse().unwrap();
    let commit: CommitId = "b".repeat(40).parse().unwrap();
    {
        let mut item = found.item_mut(parent).unwrap();
        item.advance(ItemPhase::InReview {
            pr: pr(7),
            reviews: Vec::new(),
        })
        .unwrap();
        item.ask_reviews(vec![review("inv-codex", 21, ReviewOutcome::Pending)])
            .unwrap();
        item.submit_review(&task(21), ReviewVerdict::Approve, at(40)).unwrap();
        item.complete_merged_by_human(&pr(7), at(50)).unwrap();
        item.record_merge(&head, Some(&commit)).unwrap();
    }
    found.close_round(&round_id(1), at(70), RoundEnd::Merged).unwrap();
    assert_eq!(found.item(parent).unwrap().phase(), &ItemPhase::Pending);
    let saved = serde_json::to_value(&found).unwrap();
    assert_eq!(
        saved["rounds"][0]["merge_receipt"],
        json!({"pr":pr(7),"head":head,"commit":commit})
    );
    let loaded: Team = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(serde_json::to_value(loaded).unwrap(), saved);
}

#[test]
fn an_old_merged_round_loads_with_unknown_evidence_and_saves_without_new_fields() {
    let old: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/team-before-merge-receipts.json")).unwrap();
    let found: Team = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(
        found.item("1.2".parse().unwrap()).unwrap().phase().kind(),
        PhaseKind::Done
    );
    assert_eq!(found.rounds().first().unwrap().ended(), Some(RoundEnd::Merged));
    assert_eq!(serde_json::to_value(found).unwrap(), old);
}

#[test]
fn merge_evidence_is_refused_for_pending_and_listed_items_without_changing_them() {
    let head: CommitId = "a".repeat(40).parse().unwrap();
    for (id, from) in [("1.2", PhaseKind::Pending), ("1.1", PhaseKind::Done)] {
        let mut found = team(1);
        let id = id.parse().unwrap();
        let before = found.clone();
        assert_eq!(
            found.item_mut(id).unwrap().record_merge(&head, None),
            Err(AdvanceError::Transition(InvalidAdvance {
                item: id,
                from,
                to: PhaseKind::Done,
            }))
        );
        assert_eq!(found, before);
    }
}
