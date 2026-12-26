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

#[test]
fn a_previously_approved_round_receives_merge_evidence_without_changing_its_end() {
    let mut found = team(1);
    let parent = "1.2".parse().unwrap();
    found.open_round(round_id(1), Some(parent), at(1)).unwrap();
    drive(&mut found, "1.2", PhaseKind::Approved);
    found.close_round(&round_id(1), at(45), RoundEnd::Approved).unwrap();
    let before = serde_json::to_value(found.round(&round_id(1)).unwrap()).unwrap();
    let head: CommitId = "a".repeat(40).parse().unwrap();
    let commit: CommitId = "b".repeat(40).parse().unwrap();
    {
        let mut item = found.item_mut(parent).unwrap();
        item.advance(ItemPhase::Done {
            completion: super::Completion::Merged {
                pr: pr(7),
                at: at(50),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
        item.record_merge(&head, Some(&commit)).unwrap();
    }
    found.record_round_merge(&round_id(1)).unwrap();
    let mut expected = before;
    expected["merge_receipt"] = json!({"pr":pr(7),"head":head,"commit":commit});
    assert_eq!(
        serde_json::to_value(found.round(&round_id(1)).unwrap()).unwrap(),
        expected
    );
    let saved = serde_json::to_value(&found).unwrap();
    let loaded: Team = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(serde_json::to_value(loaded).unwrap(), saved);
}

#[test]
fn round_merge_evidence_requires_a_known_merged_head_and_an_existing_latest_round() {
    use super::CloseRoundError;
    let mut found = team(1);
    let parent = "1.2".parse().unwrap();
    assert_eq!(
        found.record_round_merge(&round_id(1)),
        Err(CloseRoundError::NoSuchRound { round: round_id(1) })
    );
    found.open_round(round_id(1), Some(parent), at(1)).unwrap();
    for phase in [PhaseKind::Pending, PhaseKind::Done] {
        if phase == PhaseKind::Done {
            drive(&mut found, "1.2", phase);
        }
        let before = found.clone();
        assert_eq!(
            found.record_round_merge(&round_id(1)),
            Err(CloseRoundError::EndDoesNotFit {
                round: round_id(1),
                how: RoundEnd::Merged,
                item: Some(phase),
            })
        );
        assert_eq!(found, before);
    }
}

#[test]
fn merge_evidence_cannot_be_attached_to_an_earlier_round_of_the_item() {
    let mut found = team(1);
    let parent = "1.2".parse().unwrap();
    found.open_round(round_id(1), Some(parent), at(1)).unwrap();
    drive(&mut found, "1.2", PhaseKind::Done);
    found
        .item_mut(parent)
        .unwrap()
        .record_merge(&"a".repeat(40).parse().unwrap(), None)
        .unwrap();
    found.close_round(&round_id(1), at(70), RoundEnd::Merged).unwrap();
    let mut saved = serde_json::to_value(&found).unwrap();
    let mut later = saved["rounds"][0].clone();
    later["id"] = json!(round_id(2));
    saved["rounds"][0]["state"]["how"] = json!("abandoned");
    saved["rounds"][0]["delivery"] = json!(pr(7));
    saved["rounds"][0]["delivery_closed_at"] = json!(at(70));
    saved["rounds"].as_array_mut().unwrap().push(later);
    let mut found: Team = serde_json::from_value(saved).unwrap();
    let before = found.clone();
    assert_eq!(
        found.record_round_merge(&round_id(1)),
        Err(super::CloseRoundError::EndDoesNotFit {
            round: round_id(1),
            how: RoundEnd::Merged,
            item: Some(PhaseKind::Done),
        })
    );
    assert_eq!(found, before);
}

#[test]
fn completion_accepts_explicit_null_merge_evidence() {
    for head in [Value::Null, json!("a".repeat(40))] {
        let value = json!({"how": "merged", "pr": pr(7), "at": at(50),
            "merged_head": head, "merge_commit": null});
        let completion = serde_json::from_value::<super::Completion>(value.clone())
            .expect("explicit null evidence is a valid unknown value");
        assert_eq!(
            completion,
            super::Completion::Merged {
                pr: pr(7),
                at: at(50),
                merged_head: if head.is_null() {
                    None
                } else {
                    Some("a".repeat(40).parse().unwrap())
                },
                merge_commit: None,
            }
        );
    }
}

#[test]
fn completion_refuses_a_merge_commit_without_its_head() {
    for head in [None, Some(Value::Null)] {
        let mut value = json!({"how": "merged", "pr": pr(7), "at": at(50),
            "merge_commit": "b".repeat(40)});
        if let Some(head) = head {
            value["merged_head"] = head;
        }
        let result = serde_json::from_value::<super::Completion>(value);
        assert!(matches!(result, Err(error) if error.is_data()));
    }
}
