//! Compatibility and invalidation of the security verdict stored on an item.

use std::num::NonZeroU32;

use crate::state::fixtures::{agent, at, branch, item, pr, review, task};
use crate::state::{ItemPhase, ItemProgress, ReviewOutcome, SecurityCheckState, SecurityState};
use crate::status::ReviewVerdict;
use crate::task_list::ItemMark;

fn check(state: SecurityState) -> SecurityCheckState {
    SecurityCheckState {
        tip: "1111111111111111111111111111111111111111".parse().unwrap(),
        task: Some(task(8)),
        agent: Some(agent("inv-security")),
        state,
        fix_passes: None,
    }
}

fn reviewed(verdict: ReviewVerdict) -> ItemProgress {
    let mut progress = ItemProgress::new(item("1.1"), ItemMark::Open);
    progress
        .advance(ItemPhase::InProgress {
            assignee: agent("codex-1"),
            branch: branch("agents/codex-1/item-1-2"),
        })
        .unwrap();
    progress
        .advance(ItemPhase::InReview {
            pr: pr(7),
            reviews: vec![review("inv-codex", 5, ReviewOutcome::Submitted { verdict, at: at(30) })],
        })
        .unwrap();
    progress
}

#[test]
fn an_item_without_security_reads_as_before() {
    let old = include_str!("../../../../tests/fixtures/item-before-security.json");
    let progress: ItemProgress = serde_json::from_str(old).unwrap();
    assert_eq!(progress, ItemProgress::new(item("1.1"), ItemMark::Open));
    assert_eq!(progress.security, None);
    assert_eq!(
        serde_json::to_value(progress).unwrap(),
        serde_json::from_str::<serde_json::Value>(old).unwrap()
    );
}

#[test]
fn an_item_with_a_security_check_round_trips() {
    for state in [
        SecurityState::Running,
        SecurityState::Passed,
        SecurityState::Skipped,
        SecurityState::Blocked,
        SecurityState::AskingHuman {
            question: NonZeroU32::MIN,
        },
        SecurityState::Allowed,
        SecurityState::Refused,
    ] {
        for (task, agent) in [(None, None), (Some(task(8)), Some(agent("inv-security")))] {
            let mut progress = ItemProgress::new(item("1.1"), ItemMark::Open);
            let mut security = check(state.clone());
            security.task = task;
            security.agent = agent;
            progress.security = Some(security);
            let wire = serde_json::to_value(&progress).unwrap();
            assert_eq!(
                wire.get("security"),
                Some(&serde_json::to_value(progress.security.as_ref().unwrap()).unwrap())
            );
            assert_eq!(serde_json::from_value::<ItemProgress>(wire).unwrap(), progress);
        }
    }
}

#[test]
fn an_unknown_security_state_is_refused() {
    let err = serde_json::from_value::<SecurityState>(serde_json::json!({"state":"unrecognized"})).unwrap_err();
    assert_eq!(err.classify(), serde_json::error::Category::Data);
    let zero =
        serde_json::from_value::<SecurityState>(serde_json::json!({"state":"asking_human", "question":0})).unwrap_err();
    assert_eq!(zero.classify(), serde_json::error::Category::Data);
}

#[test]
fn reopening_the_review_drops_the_security_check() {
    let mut progress = reviewed(ReviewVerdict::Approve);
    let ItemPhase::InReview { pr, reviews } = progress.phase().clone() else {
        panic!("in review")
    };
    progress.advance(ItemPhase::Approved { pr, reviews }).unwrap();
    progress.security = Some(check(SecurityState::Passed));
    progress.reopen_review_after_conflict().unwrap();
    assert_eq!(progress.security, None);
    assert!(matches!(progress.phase(), ItemPhase::InReview { reviews, .. } if reviews.is_empty()));
}

#[test]
fn a_fix_pass_drops_the_security_check() {
    let mut progress = reviewed(ReviewVerdict::RequestChanges);
    progress.security = Some(check(SecurityState::Blocked));
    progress
        .advance(ItemPhase::Fixing {
            assignee: agent("codex-1"),
            branch: branch("agents/codex-1/item-1-2"),
            pr: pr(7),
        })
        .unwrap();
    assert_eq!(progress.security, None);
    assert_eq!(progress.fix_passes().len(), 1);
}

#[test]
fn an_invalid_review_transition_keeps_the_security_check() {
    let mut progress = ItemProgress::new(item("1.1"), ItemMark::Open);
    progress.security = Some(check(SecurityState::Passed));
    let before = progress.clone();
    assert!(matches!(
        progress.reopen_review_after_conflict(),
        Err(crate::state::AdvanceError::Transition(_))
    ));
    assert_eq!(progress, before);
}

#[test]
fn a_failed_base_gate_fix_pass_drops_the_security_check() {
    use crate::state::{GateOutcome, GateResult};

    let mut progress = reviewed(ReviewVerdict::Approve);
    let ItemPhase::InReview { pr, reviews } = progress.phase().clone() else {
        panic!("in review")
    };
    progress.advance(ItemPhase::Approved { pr, reviews }).unwrap();
    progress.security = Some(check(SecurityState::Passed));
    progress
        .start_base_gate_fix(
            agent("codex-1"),
            branch("main"),
            GateResult {
                head: check(SecurityState::Passed).tip,
                finished_at: at(40),
                outcome: GateOutcome::TimedOut,
                log: "/example/gate.log".parse().unwrap(),
                check: None,
            },
            at(40),
        )
        .unwrap();
    assert_eq!(progress.security, None);
}

#[test]
fn the_documented_security_wire_shape_matches_an_item() {
    let example = r#"{"tip":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","task":null,"agent":null,"state":{"state":"asking_human","question":1}}"#;
    assert!(include_str!("../../../../../../docs/state.md").contains(example));
    let mut progress = ItemProgress::new(item("1.1"), ItemMark::Open);
    progress.security = Some(SecurityCheckState {
        tip: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap(),
        task: None,
        agent: None,
        state: SecurityState::AskingHuman {
            question: NonZeroU32::MIN,
        },
        fix_passes: None,
    });
    let wire = serde_json::to_value(progress).unwrap();
    assert_eq!(
        wire.get("security"),
        Some(&serde_json::from_str::<serde_json::Value>(example).unwrap())
    );
}

#[test]
fn a_stage_send_back_starts_a_fix_pass_of_an_approved_item() {
    let mut progress = reviewed(ReviewVerdict::Approve);
    let ItemPhase::InReview { pr: open, reviews } = progress.phase().clone() else {
        panic!("in review")
    };
    progress.advance(ItemPhase::Approved { pr: open, reviews }).unwrap();
    let stage_review = review(
        "inv-stage",
        6,
        ReviewOutcome::Submitted {
            verdict: ReviewVerdict::RequestChanges,
            at: at(40),
        },
    );
    progress
        .send_back_for_stage(stage_review, agent("codex-1"), branch("agents/codex-1/item-1-2"))
        .unwrap();
    assert_eq!(
        progress.phase(),
        &ItemPhase::Fixing {
            assignee: agent("codex-1"),
            branch: branch("agents/codex-1/item-1-2"),
            pr: pr(7),
        }
    );
    assert_eq!(progress.fix_passes().len(), 1);
}

#[test]
fn an_older_security_check_without_fix_passes_loads() {
    let old = include_str!("../../../../tests/fixtures/item-before-security-fix-passes.json");
    let progress: ItemProgress = serde_json::from_str(old).unwrap();
    let security = progress.security.as_ref().expect("has security");
    assert_eq!(security.fix_passes, None);
    let wire = serde_json::to_value(&progress).unwrap();
    let old_value: serde_json::Value = serde_json::from_str(old).unwrap();
    assert_eq!(wire.get("security"), old_value.get("security"));
}
