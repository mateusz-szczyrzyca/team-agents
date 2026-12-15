//! Stable numbering and unanimous verification through the ledger API.
use super::*;
use crate::state::{ReviewOutcome, Timestamp};
fn review(name: &str, n: &str) -> Review {
    Review {
        reviewer: name.parse().unwrap(),
        task: format!("task-20261111-153002-{n}").parse().unwrap(),
        requested_at: "2026-11-11T15:30:02Z".parse::<Timestamp>().unwrap(),
        outcome: ReviewOutcome::Pending,
    }
}
fn finding(severity: Severity, text: &str) -> Finding {
    Finding {
        severity,
        rule: "ERR-3".into(),
        place: "src/lib.rs:1".into(),
        text: text.into(),
        check: "read src/lib.rs:1".into(),
    }
}
#[test]
fn numbers_follow_request_order_over_two_reports_and_two_passes() {
    let reviews = [review("inv-codex", "k3x9"), review("inv-opus", "k3x8")];
    let mut ledger = Findings::default();
    ledger.record(
        reviews[1].task.clone(),
        Report {
            findings: vec![finding(Severity::Major, "second")],
            answers: vec![],
        },
    );
    ledger.record(
        reviews[0].task.clone(),
        Report {
            findings: vec![finding(Severity::Minor, "first")],
            answers: vec![],
        },
    );
    let mut ledger: Findings = serde_json::from_str(&serde_json::to_string(&ledger).unwrap()).unwrap();
    ledger.finish(&reviews, NonZeroU32::MIN).unwrap();
    assert_eq!(
        ledger
            .entries
            .iter()
            .map(|entry| (
                entry.number.get(),
                entry.finding.text.as_str(),
                entry.reporter.as_str(),
                entry.pass.get(),
                entry.status
            ))
            .collect::<Vec<_>>(),
        vec![
            (1, "first", "inv-codex", 1, FindingStatus::Open),
            (2, "second", "inv-opus", 1, FindingStatus::Open)
        ]
    );
    for review in &reviews {
        ledger.record(
            review.task.clone(),
            Report {
                findings: vec![finding(Severity::Minor, review.reviewer.as_str())],
                answers: vec![
                    (NonZeroU32::MIN, Answer::Resolved),
                    (NonZeroU32::new(2).unwrap(), Answer::Resolved),
                ],
            },
        );
    }
    ledger.finish(&reviews, NonZeroU32::new(2).unwrap()).unwrap();
    assert_eq!(
        ledger
            .entries
            .iter()
            .map(|entry| (entry.number.get(), entry.pass.get(), entry.status))
            .collect::<Vec<_>>(),
        vec![
            (1, 1, FindingStatus::Resolved),
            (2, 1, FindingStatus::Resolved),
            (3, 2, FindingStatus::Open),
            (4, 2, FindingStatus::Open)
        ]
    );
    assert_eq!(
        serde_json::from_str::<Findings>(&serde_json::to_string(&ledger).unwrap()).unwrap(),
        ledger
    );
}
#[test]
fn one_open_vote_keeps_the_finding_open_and_missing_reports_do_not_resolve() {
    let reviews = [review("inv-codex", "k3x9"), review("inv-opus", "k3x8")];
    let mut ledger = Findings::default();
    ledger.record(
        reviews[0].task.clone(),
        Report {
            findings: vec![finding(Severity::Major, "broken")],
            answers: vec![],
        },
    );
    ledger.finish(&reviews, NonZeroU32::MIN).unwrap();
    assert_eq!(ledger.open(), vec![(NonZeroU32::MIN, Severity::Major)]);
    ledger.record(
        reviews[0].task.clone(),
        Report {
            findings: vec![],
            answers: vec![(NonZeroU32::MIN, Answer::Resolved)],
        },
    );
    ledger.record(
        reviews[1].task.clone(),
        Report {
            findings: vec![],
            answers: vec![(
                NonZeroU32::MIN,
                Answer::Open {
                    why: "still broken".into(),
                },
            )],
        },
    );
    ledger.finish(&reviews, NonZeroU32::new(2).unwrap()).unwrap();
    assert_eq!(ledger.open(), vec![(NonZeroU32::MIN, Severity::Major)]);
    ledger.record(
        reviews[0].task.clone(),
        Report {
            findings: vec![],
            answers: vec![(NonZeroU32::MIN, Answer::Resolved)],
        },
    );
    ledger.finish(&reviews, NonZeroU32::new(3).unwrap()).unwrap();
    assert_eq!(ledger.open(), vec![(NonZeroU32::MIN, Severity::Major)]);
}

fn recorded(number: u32) -> RecordedFinding {
    RecordedFinding {
        number: NonZeroU32::new(number).unwrap(),
        finding: finding(Severity::Minor, "text"),
        reporter: "inv-codex".parse().unwrap(),
        pass: NonZeroU32::MIN,
        status: FindingStatus::Open,
    }
}

#[test]
fn a_ledger_is_built_only_from_entries_numbered_one_to_n_in_order() {
    for (numbers, expected) in [
        (vec![1, 1], InvalidFindingNumbers { expected: 2, found: 1 }),
        (vec![2, 1], InvalidFindingNumbers { expected: 1, found: 2 }),
        (vec![1, 3], InvalidFindingNumbers { expected: 2, found: 3 }),
        (vec![2], InvalidFindingNumbers { expected: 1, found: 2 }),
    ] {
        let entries = numbers.iter().map(|n| recorded(*n)).collect();
        assert_eq!(Findings::new(entries), Err(expected), "numbers {numbers:?}");
    }
}

#[test]
fn a_ledger_of_entries_numbered_in_order_keeps_them() {
    for count in [0, 1, 3] {
        let entries: Vec<_> = (1..=count).map(recorded).collect();
        let ledger = Findings::new(entries.clone()).unwrap();
        assert_eq!(ledger.entries(), entries.as_slice());
        assert_eq!(ledger.comment, None);
    }
}

/// A ledger of one blocker, numbered 1, reported in pass 1.
fn ledger_with_a_blocker() -> Findings {
    let mut entry = recorded(1);
    entry.finding.severity = Severity::Blocker;
    Findings::new(vec![entry]).unwrap()
}

#[test]
fn an_accepted_finding_is_settled_and_kept_across_a_save() {
    let mut ledger = ledger_with_a_blocker();
    let head = "0123456789abcdef0123456789abcdef01234567"
        .parse::<crate::state::CommitId>()
        .unwrap();
    let mut accepted = crate::review_response::opinion::HumanAcceptances::default();
    accepted.insert(NonZeroU32::new(8).unwrap(), NonZeroU32::MIN);

    let answers = ledger.answer_opinions_accepting(
        "FINDING 1: ACCEPTED — questions-8: known limitation",
        NonZeroU32::MIN,
        &head,
        crate::review_response::opinion::Permission::Disabled,
        &accepted,
    );

    assert!(answers.is_ok(), "{answers:?}");
    assert_eq!(ledger.entries()[0].status, FindingStatus::AcceptedByHuman);
    assert_eq!(ledger.open(), Vec::new());
    let saved = serde_json::to_string(&ledger).unwrap();
    let restored: Findings = serde_json::from_str(&saved).unwrap();
    assert_eq!(restored, ledger);
    assert_eq!(
        restored.accepted.get(&NonZeroU32::MIN),
        Some(&Acceptance {
            questions: NonZeroU32::new(8).unwrap(),
            why: "known limitation".to_owned(),
        })
    );
}

#[test]
fn a_ledger_without_accepted_reads_as_before() {
    let saved = include_str!("../../../tests/fixtures/findings-before-accepted.json");

    let ledger: Findings = serde_json::from_str(saved).unwrap();

    assert_eq!(ledger.entries().len(), 1);
    assert_eq!(ledger.entries()[0].status, FindingStatus::Open);
    assert!(ledger.accepted.is_empty());
    assert!(!serde_json::to_string(&ledger).unwrap().contains("accepted"));
}

/// A ledger whose finding 1 the human accepted, as the lead's answer names questions 8.
fn accepted_ledger() -> Findings {
    let mut ledger = ledger_with_a_blocker();
    let head = "0123456789abcdef0123456789abcdef01234567"
        .parse::<crate::state::CommitId>()
        .unwrap();
    let mut accepted = crate::review_response::opinion::HumanAcceptances::default();
    accepted.insert(NonZeroU32::new(8).unwrap(), NonZeroU32::MIN);
    ledger
        .answer_opinions_accepting(
            "FINDING 1: ACCEPTED — questions-8: known limitation",
            NonZeroU32::MIN,
            &head,
            crate::review_response::opinion::Permission::Disabled,
            &accepted,
        )
        .unwrap();
    ledger
}

/// Reads a ledger's wire form as [`Findings`] does, returning the boundary's error.
fn load(value: serde_json::Value) -> Result<Findings, InvalidFindings> {
    let wire: FindingsWire = serde_json::from_value(value).expect("the wire form of a ledger parses");
    Findings::try_from(wire)
}

#[test]
fn an_acceptance_without_its_finding_status_or_reason_is_refused_at_load() {
    let valid = serde_json::to_value(accepted_ledger()).unwrap();
    load(valid.clone()).expect("a valid ledger with its acceptance loads");

    let mut status_reverted = valid.clone();
    status_reverted["entries"][0]["status"] = serde_json::json!("open");
    let mut record_dropped = valid.clone();
    record_dropped.as_object_mut().unwrap().remove("accepted");
    let mut reason_empty = valid.clone();
    reason_empty["accepted"]["1"]["why"] = serde_json::json!("");
    let mut unknown_number = valid;
    unknown_number["accepted"]["2"] = serde_json::json!({ "questions": 8, "why": "known limitation" });

    for value in [status_reverted, record_dropped, reason_empty, unknown_number] {
        assert!(matches!(load(value), Err(InvalidFindings::Acceptance(_))));
    }
}
