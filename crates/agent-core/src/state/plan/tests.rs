use std::str::FromStr;

use super::*;
use crate::ids::ItemId;

#[test]
fn legacy_plan_keeping_without_refused_gate_loads() {
    let json = r#"{"sent_back":2,"granted":1,"stage":"open"}"#;
    let keeping: PlanKeeping = serde_json::from_str(json).expect("deserialize legacy PlanKeeping");
    assert_eq!(keeping.sent_back(), 2);
    assert_eq!(keeping.granted(), 1);
    assert_eq!(keeping.stage(), PlanStage::Open);
    assert_eq!(keeping.refused_gate(), []);
}

#[test]
fn plan_keeping_with_multiple_refused_gate_entries_roundtrips() {
    let mut keeping = PlanKeeping::default();
    let step1 = ItemId::from_str("1.1").unwrap();
    let step2 = ItemId::from_str("1.2").unwrap();
    keeping.add_refused_gate(step1, "agent gate".to_owned());
    keeping.add_refused_gate(step2, "make gate".to_owned());
    // Repeated addition of the same step and command is deduplicated
    keeping.add_refused_gate(step1, "agent gate".to_owned());

    assert_eq!(
        keeping.refused_gate(),
        &[(step1, "agent gate".to_owned()), (step2, "make gate".to_owned())]
    );

    let json = serde_json::to_string(&keeping).expect("serialize PlanKeeping");
    assert!(
        json.contains(r#""refused_gate":[["1.1","agent gate"],["1.2","make gate"]]"#),
        "{json}"
    );

    let loaded: PlanKeeping = serde_json::from_str(&json).expect("deserialize PlanKeeping");
    assert_eq!(loaded.refused_gate(), keeping.refused_gate());

    let taken = keeping.take_refused_gate();
    assert_eq!(taken.len(), 2);
    assert_eq!(keeping.refused_gate(), []);
}

#[test]
fn legacy_mismatch_reason_without_title_or_reason_loads() {
    let json = r#"{"kind":"mismatch","step":"1.1","check":"cargo test","tail":"some error"}"#;
    let reason: PlanReason = serde_json::from_str(json).expect("deserialize legacy PlanReason::Mismatch");
    match reason {
        PlanReason::Mismatch {
            step,
            title,
            check,
            reason,
            tail,
        } => {
            assert_eq!(step, ItemId::from_str("1.1").unwrap());
            assert_eq!(title, "");
            assert_eq!(check.as_deref(), Some("cargo test"));
            assert_eq!(reason, None);
            assert_eq!(tail, "some error");
        }
        other => panic!("expected Mismatch, got {other:?}"),
    }
}

#[test]
fn running_plan_check_roundtrips_and_is_omitted_when_cleared() {
    use crate::status::RunOutcome;

    let mut keeping = PlanKeeping::default();
    let check = RunningPlanCheck {
        run: "run-20261122-060000-abcd".parse().unwrap(),
        end: RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
        pause: None,
        made_progress: true,
        final_message: Some("Finished.\nSTATUS: DONE".to_owned()),
        ended_at: None,
    };
    keeping.set_running_check(Some(check.clone()));
    assert_eq!(keeping.running_check(), Some(&check));

    let json = serde_json::to_string(&keeping).expect("serialize PlanKeeping with running_check");
    assert!(json.contains(r#""running_check":"#), "{json}");
    let loaded: PlanKeeping = serde_json::from_str(&json).expect("deserialize PlanKeeping with running_check");
    assert_eq!(loaded.running_check(), Some(&check));

    keeping.set_running_check(None);
    assert_eq!(keeping.running_check(), None);
    let cleared_json = serde_json::to_string(&keeping).expect("serialize cleared PlanKeeping");
    assert!(!cleared_json.contains("running_check"), "{cleared_json}");
}

#[test]
fn state_from_main_before_running_check_loads() {
    let fixture = include_str!("../../../tests/fixtures/state-v0-36-before-proposals.json");
    let state = crate::state::State::from_json(fixture).expect("legacy state from main loads");
    assert_eq!(state.teams().len(), 3);
}

#[test]
fn legacy_member_without_plan_persists_running_plan_check_without_enabling_plan_keeping() {
    use crate::decide::outcome::{Pause, PauseReason};
    use crate::state::Member;
    use crate::state::fixtures::{at, normal, task};

    let mut member = Member::without_plan(task(1), normal("claude-1"));
    assert_eq!(member.plan(), None);
    assert_eq!(member.plan_running_check(), None);

    let check = RunningPlanCheck {
        run: "run-20261122-060000-abcd".parse().unwrap(),
        end: RunEnd::RateLimited,
        pause: Some(Pause {
            until: at(600),
            reason: PauseReason::RateLimit,
            kind: crate::decide::refusal::Kind::RateLimit,
            evidence: "429 Too Many Requests".to_owned(),
        }),
        made_progress: false,
        final_message: None,
        ended_at: None,
    };
    member.set_plan_running_check(Some(check.clone()));
    assert_eq!(member.plan(), None, "legacy member still has no PlanKeeping");
    assert_eq!(member.plan_running_check(), Some(&check));

    let json = serde_json::to_string(&member).expect("serialize legacy member with running_check");
    assert!(json.contains(r#""running_check":"#), "{json}");
    let loaded: Member = serde_json::from_str(&json).expect("deserialize legacy member with running_check");
    assert_eq!(loaded.plan(), None);
    assert_eq!(loaded.plan_running_check(), Some(&check));

    member.set_plan_running_check(None);
    assert_eq!(member.plan_running_check(), None);
    let cleared = serde_json::to_string(&member).expect("serialize cleared legacy member");
    assert!(!cleared.contains("running_check"), "{cleared}");
}

#[test]
fn running_plan_check_round_trips_original_ended_at_timestamp() {
    use crate::state::fixtures::at;
    use crate::status::RunOutcome;

    let check = RunningPlanCheck {
        run: "run-20261122-060000-abcd".parse().unwrap(),
        end: RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
        pause: None,
        made_progress: true,
        final_message: Some("STATUS: DONE".to_owned()),
        ended_at: Some(at(123)),
    };
    let json = serde_json::to_string(&check).expect("serialize RunningPlanCheck with ended_at");
    let loaded: RunningPlanCheck = serde_json::from_str(&json).expect("deserialize RunningPlanCheck with ended_at");
    assert_eq!(loaded.ended_at, Some(at(123)));
}

#[test]
fn fault_and_mismatch_rejects_meaningless_fault_and_legacy_member_persists_refused_gate() {
    use crate::state::Member;
    use crate::state::fixtures::{normal, task};

    let bad_fault = r#"{"kind":"fault_and_mismatch","fault":{"kind":"mismatch","step":"1.1"},"mismatch":{"kind":"mismatch","step":"1.1"}}"#;
    assert!(
        serde_json::from_str::<PlanReason>(bad_fault).is_err(),
        "FaultAndMismatch must refuse a mismatch inside fault"
    );
    let bad_nested = r#"{"kind":"fault_and_mismatch","fault":{"kind":"fault_and_mismatch","fault":{"kind":"unfinished","steps":["1.2"]},"mismatch":{"kind":"mismatch","step":"1.1"}},"mismatch":{"kind":"mismatch","step":"1.1"}}"#;
    assert!(
        serde_json::from_str::<PlanReason>(bad_nested).is_err(),
        "FaultAndMismatch must refuse nesting itself"
    );
    let valid = r#"{"kind":"fault_and_mismatch","fault":{"kind":"unfinished","steps":["1.2"]},"mismatch":{"step":"1.1","title":"Build","check":"cargo test","reason":"exit 1","tail":"err"}}"#;
    assert!(
        serde_json::from_str::<PlanReason>(valid).is_ok(),
        "FaultAndMismatch must accept a valid PlanFault and StepMismatch"
    );

    let step1 = ItemId::from_str("1.1").unwrap();
    let mut legacy = Member::without_plan(task(1), normal("claude-1"));
    legacy.add_plan_refused_gate(step1, "make gate".to_owned());
    assert_eq!(legacy.plan(), None, "legacy member must stay without PlanKeeping");
    assert_eq!(
        legacy.plan_refused_gate(),
        &[(step1, "make gate".to_owned())],
        "legacy member must retain refused gate notice"
    );
    let json = serde_json::to_string(&legacy).expect("serialize legacy member with refused_gate");
    let mut loaded: Member = serde_json::from_str(&json).expect("deserialize legacy member with refused_gate");
    assert_eq!(loaded.plan(), None);
    assert_eq!(loaded.plan_refused_gate(), &[(step1, "make gate".to_owned())]);
    assert_eq!(loaded.take_plan_refused_gate(), vec![(step1, "make gate".to_owned())]);
    assert_eq!(loaded.plan_refused_gate(), &[]);
}

#[test]
fn close_for_next_item_starts_the_plan_keeping_again_and_keeps_its_tied_requirements() {
    use crate::status::RunOutcome;

    let mut keeping = PlanKeeping::new();
    keeping.tie_requirements();
    for _ in 0..3 {
        keeping.send_back(PlanReason::Missing);
    }
    keeping.grant_another();
    keeping.release();
    keeping.send_back(PlanReason::Missing);
    keeping.answered(NonZeroU32::new(2).unwrap());
    keeping.add_refused_gate(ItemId::from_str("1.1").unwrap(), "agent gate".to_owned());
    keeping.set_running_check(Some(RunningPlanCheck {
        run: "run-20261122-060000-abcd".parse().unwrap(),
        end: RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
        pause: None,
        made_progress: true,
        final_message: None,
        ended_at: None,
    }));

    keeping.close_for_next_item();

    assert_eq!(keeping.sent_back(), 0);
    assert_eq!(keeping.granted(), 0);
    assert_eq!(keeping.stage(), PlanStage::Open);
    assert_eq!(keeping.pending(), None);
    assert_eq!(keeping.unread_answers(), None);
    assert_eq!(keeping.refused_gate(), []);
    assert_eq!(keeping.running_check(), None);
    assert!(keeping.judging());
    assert!(keeping.requirements_tied());
}

#[test]
fn an_accepted_plan_starts_the_next_count_again() {
    let mut keeping = PlanKeeping::default();
    for _ in 0..3 {
        keeping.send_back(PlanReason::Missing);
    }
    keeping.grant_another();

    keeping.accept();

    assert_eq!(keeping.spent(), 0);
    assert_eq!(keeping.limit(3), 3);
    assert_eq!(keeping.sent_back(), 3);

    keeping.send_back(PlanReason::Missing);

    assert_eq!(keeping.sent_back(), 1);
    assert_eq!(keeping.granted(), 0);
    assert_eq!(keeping.spent(), 1);
    assert_eq!(keeping.limit(3), 3);
}

#[test]
fn once_more_after_an_accept_counts_from_zero() {
    let mut keeping = PlanKeeping::default();
    for _ in 0..3 {
        keeping.send_back(PlanReason::Missing);
    }
    keeping.accept();

    keeping.once_more();

    assert_eq!(keeping.sent_back(), 1);
    assert_eq!(keeping.granted(), 1);
    assert_eq!(keeping.stage(), PlanStage::Open);
}

#[test]
fn the_accepted_mark_round_trips_and_an_old_keeping_loads_without_it() {
    let mut accepted = PlanKeeping::default();
    accepted.send_back(PlanReason::Missing);
    accepted.accept();
    let json = serde_json::to_string(&accepted).expect("serialize accepted PlanKeeping");
    assert!(json.contains(r#""accepted":true"#), "accepted mark missing from {json}");
    let loaded: PlanKeeping = serde_json::from_str(&json).expect("deserialize accepted PlanKeeping");
    assert_eq!(loaded, accepted);

    let mut plain = PlanKeeping::default();
    plain.send_back(PlanReason::Missing);
    let plain_json = serde_json::to_string(&plain).expect("serialize PlanKeeping");
    assert!(
        !plain_json.contains("accepted"),
        "unaccepted keeping writes a mark: {plain_json}"
    );

    let old: PlanKeeping =
        serde_json::from_str(r#"{"sent_back":2,"granted":0,"stage":"open"}"#).expect("deserialize old PlanKeeping");
    assert_eq!(old.spent(), 2);
}

/// The accepted mark must not survive the next item. `close_for_next_item` zeroes the counts, and every operation that
/// starts a new count clears the mark too, so after a close the mark is visible only in the serialized keeping: it is
/// written as `"accepted":true` while it is set. Without the reset in `close_for_next_item` this test fails.
#[test]
fn the_next_item_clears_the_accepted_mark() {
    let mut keeping = PlanKeeping::default();
    keeping.send_back(PlanReason::Missing);
    keeping.accept();
    keeping.close_for_next_item();

    let json = serde_json::to_string(&keeping).expect("serialize PlanKeeping");

    assert!(
        !json.contains("accepted"),
        "the next item keeps no accepted mark: {json}"
    );
}

#[test]
fn lost_titles_round_trip_and_a_keeping_written_before_them_loads_with_none() {
    let legacy: PlanKeeping = serde_json::from_str(r#"{"sent_back":1,"granted":0,"stage":"open","seeded_steps":[]}"#)
        .expect("deserialize a PlanKeeping written before lost titles");
    assert_eq!(legacy.lost_titles(), []);

    let mut keeping = PlanKeeping::default();
    let titles = vec![LostTitle {
        id: ItemId::from_str("3.3").unwrap(),
        title: "RED+GREEN: `resources_in_agents_toml_are_refused` — żółć".to_owned(),
    }];
    keeping.keep_lost_titles(titles.clone());
    assert_eq!(keeping.lost_titles(), titles.as_slice());

    let json = serde_json::to_string(&keeping).expect("serialize PlanKeeping with lost titles");
    let loaded: PlanKeeping = serde_json::from_str(&json).expect("deserialize PlanKeeping with lost titles");
    assert_eq!(loaded.lost_titles(), titles.as_slice());

    keeping.keep_lost_titles(Vec::new());
    let cleared = serde_json::to_string(&keeping).expect("serialize PlanKeeping without lost titles");
    assert!(!cleared.contains("lost_titles"), "{cleared}");
}
