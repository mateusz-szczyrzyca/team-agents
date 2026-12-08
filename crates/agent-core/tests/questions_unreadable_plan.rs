//! `PlanReason::QuestionsUnreadable`, legacy `PlanReason::Unreadable` state loading, and
//! `HarnessPrompt::QuestionsUnreadable` catalog entry.

use std::num::NonZeroU32;

use agent_core::prompt::{Audience, HarnessPrompt};
use agent_core::state::{PlanReason, State};

#[test]
fn questions_unreadable_reason_serializes_and_roundtrips() {
    let number = NonZeroU32::new(2).unwrap();
    let reason = PlanReason::questions_unreadable(number, "line 3: expected ## N. Title");

    assert_eq!(
        reason,
        PlanReason::QuestionsUnreadable {
            number,
            detail: "line 3: expected ## N. Title".to_owned(),
        }
    );

    let json = serde_json::to_string(&reason).expect("serialize PlanReason::QuestionsUnreadable");
    assert!(json.contains(r#""kind":"questions_unreadable""#), "{json}");
    assert!(json.contains(r#""number":2"#), "{json}");

    let loaded: PlanReason = serde_json::from_str(&json).expect("deserialize PlanReason::QuestionsUnreadable");
    assert_eq!(loaded, reason);
}

#[test]
fn legacy_state_with_pending_unreadable_plan_reason_loads() {
    let fixture = include_str!("fixtures/state-before-shares.json");
    let target = r#""sent_back": 0,
            "granted": 0,
            "stage": "open""#;
    let with_pending = r#""sent_back": 1,
            "granted": 0,
            "stage": "open",
            "pending": {
              "kind": "unreadable",
              "line": 3,
              "detail": "line 3: unexpected line"
            }"#;
    assert!(fixture.contains(target), "fixture shape changed");
    let json = fixture.replacen(target, with_pending, 1);

    let state = State::from_json(&json).expect("legacy state with pending PlanReason::Unreadable loads");
    let task = "task-20261111-153001-k3x9".parse().unwrap();
    let found = state.find_task(&task).expect("member exists");
    let keeping = found.member.plan().expect("member keeps a plan");
    assert_eq!(keeping.sent_back(), 1);
    assert_eq!(
        keeping.pending(),
        Some(&PlanReason::Unreadable {
            line: NonZeroU32::new(3),
            detail: "line 3: unexpected line".to_owned(),
        })
    );
}

#[test]
fn questions_unreadable_prompt_is_in_catalog_with_file_and_error() {
    assert!(
        HarnessPrompt::ALL.contains(&HarnessPrompt::QuestionsUnreadable),
        "HarnessPrompt::QuestionsUnreadable must be in HarnessPrompt::ALL"
    );
    let spec = HarnessPrompt::QuestionsUnreadable.spec();
    assert_eq!(spec.path(), "harness/run/questions-unreadable.md");
    assert_eq!(spec.audience(), Audience::Model);
    assert_eq!(spec.variables(), &["error", "file"]);
}
