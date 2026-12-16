//! Unanimity, rejection, persistence and the one-shot explanation rule.
use super::*;
use crate::config::Config;
use crate::review_findings::Finding;
use crate::state::{Review, ReviewOutcome, Timestamp};

fn review(name: &str, suffix: &str) -> Review {
    Review {
        reviewer: name.parse().unwrap(),
        task: format!("task-20261111-153002-{suffix}").parse().unwrap(),
        requested_at: "2026-11-11T15:30:02Z".parse::<Timestamp>().unwrap(),
        outcome: ReviewOutcome::Pending,
    }
}
fn ledger() -> (Findings, Vec<Review>) {
    let reviews = vec![review("inv-codex", "k3x9"), review("inv-opus", "k3x8")];
    let mut ledger = Findings::verifying(Config::from_toml_str("").unwrap().review().min_first_full_reviews());
    ledger.record(
        reviews[0].task.clone(),
        Report {
            findings: vec![Finding {
                severity: Severity::Major,
                rule: "TYP-3".into(),
                place: "src/lib.rs:1".into(),
                text: "units → newtype".into(),
                check: "read the signature".into(),
            }],
            answers: vec![],
        },
    );
    ledger.finish(&reviews, NonZeroU32::MIN).unwrap();
    (ledger, reviews)
}
#[test]
fn every_acceptance_downgrades_once_and_retains_each_verifier_evidence() {
    let (mut ledger, reviews) = ledger();
    ledger
        .answer_lead("FINDING 1: EXPLAINED — explicit units in the API", 1)
        .unwrap();
    assert_eq!(ledger.disputes().unwrap().explanations.len(), 1);
    for review in &reviews {
        let report = ledger
            .parse_report("FINDING 1: ACCEPTED — sufficient contract", ReviewVerdict::Approve)
            .unwrap();
        ledger.record(review.task.clone(), report);
    }
    ledger.finish(&reviews, NonZeroU32::new(2).unwrap()).unwrap();
    assert_eq!(ledger.entries()[0].finding.severity, Severity::Minor);
    assert_eq!(ledger.entries()[0].status, FindingStatus::Open);
    let explanation = &ledger.disputes().unwrap().explanations[&NonZeroU32::MIN];
    assert_eq!(
        (explanation.status, explanation.why.as_str(), explanation.votes.len()),
        (ExplanationStatus::Accepted, "explicit units in the API", 2)
    );
    assert_eq!(
        serde_json::from_str::<Findings>(&serde_json::to_string(&ledger).unwrap()).unwrap(),
        ledger
    );
}
#[test]
fn one_rejection_requires_a_fix_and_any_verifier_can_raise() {
    let (mut ledger, reviews) = ledger();
    ledger.answer_lead("FINDING 1: EXPLAINED — clear units", 1).unwrap();
    assert_eq!(ledger.disputes().unwrap().answered_pass, 1);
    for (review, line, verdict) in [
        (&reviews[0], "ACCEPTED — fine", ReviewVerdict::Approve),
        (
            &reviews[1],
            "REJECTED — caller can swap units",
            ReviewVerdict::RequestChanges,
        ),
    ] {
        ledger.record(
            review.task.clone(),
            ledger.parse_report(&format!("FINDING 1: {line}"), verdict).unwrap(),
        );
    }
    ledger.finish(&reviews, NonZeroU32::new(2).unwrap()).unwrap();
    assert_eq!(
        (
            ledger.entries()[0].finding.severity,
            ledger.disputes().unwrap().explanations[&NonZeroU32::MIN].status
        ),
        (Severity::Major, ExplanationStatus::Rejected)
    );
    assert!(matches!(
        ledger.answer_lead("FINDING 1: EXPLAINED — retry", 2),
        Err(ResponseError {
            number: NonZeroU32::MIN,
            ..
        })
    ));
    ledger.answer_lead("FINDING 1: FIXED", 2).unwrap();
    for (review, line) in [
        (&reviews[0], "RESOLVED"),
        (&reviews[1], "RAISED [BLOCKER] — still broken"),
    ] {
        let verdict = if line == "RESOLVED" {
            ReviewVerdict::Approve
        } else {
            ReviewVerdict::RequestChanges
        };
        ledger.record(
            review.task.clone(),
            ledger.parse_report(&format!("FINDING 1: {line}"), verdict).unwrap(),
        );
    }
    ledger.finish(&reviews, NonZeroU32::new(3).unwrap()).unwrap();
    assert_eq!(
        (ledger.entries()[0].finding.severity, ledger.entries()[0].status),
        (Severity::Blocker, FindingStatus::Open)
    );
    assert_eq!(ledger.disputes().unwrap().raised[0].reviewer, reviews[1].reviewer);
}

#[test]
fn an_accepted_explanation_cannot_be_raised_until_its_file_changes() {
    use crate::decide::checks::{Change, FileChange, Lines};
    let (mut ledger, reviews) = ledger();
    ledger
        .answer_lead("FINDING 1: EXPLAINED — documented units", 1)
        .unwrap();
    for review in &reviews {
        ledger.record(
            review.task.clone(),
            ledger
                .parse_report("FINDING 1: ACCEPTED — sufficient", ReviewVerdict::Approve)
                .unwrap(),
        );
    }
    ledger.finish(&reviews, NonZeroU32::new(2).unwrap()).unwrap();
    let head = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap();
    ledger.accepted_at(&head);
    let raised = "FINDING 1: RAISED [MAJOR] — changed units";
    assert!(matches!(
        ledger.parse_report(raised, ReviewVerdict::RequestChanges),
        Err(ReportError { line: 1, .. })
    ));
    let files = [FileChange {
        path: "unrelated.rs".parse().unwrap(),
        change: Change::Modified,
        lines: Lines::Text { added: 1, removed: 1 },
    }];
    ledger.changed_since_acceptance(&head, &files);
    assert!(matches!(
        ledger.parse_report(raised, ReviewVerdict::RequestChanges),
        Err(ReportError { line: 1, .. })
    ));
    let files = [FileChange {
        path: "src/lib.rs".parse().unwrap(),
        change: Change::Modified,
        lines: Lines::Text { added: 1, removed: 1 },
    }];
    ledger.changed_since_acceptance(&"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".parse().unwrap(), &files);
    assert!(matches!(
        ledger.parse_report(raised, ReviewVerdict::RequestChanges),
        Err(ReportError { line: 1, .. })
    ));
    ledger.changed_since_acceptance(&head, &files);
    assert_eq!(
        ledger
            .parse_report(raised, ReviewVerdict::RequestChanges)
            .unwrap()
            .answers,
        vec![(
            NonZeroU32::MIN,
            Answer::Raised {
                severity: Severity::Major,
                why: "changed units".into()
            }
        )]
    );
    ledger.changed_since_acceptance(&head, &[]);
    assert!(matches!(
        ledger.parse_report(raised, ReviewVerdict::RequestChanges),
        Err(ReportError { line: 1, .. })
    ));
}

#[test]
fn lead_state_accepts_open_minor_numbers_with_blockers() {
    let (mut ledger, _) = ledger();
    let mut minor = ledger.entries()[0].clone();
    minor.number = NonZeroU32::new(2).unwrap();
    minor.finding.severity = Severity::Minor;
    ledger.entries.push(minor);
    assert_eq!(
        ledger.answer_lead("FINDING 1: FIXED — tested\nFINDING 2: FIXED\nSTATUS: DONE", 1),
        Ok(vec![
            (NonZeroU32::MIN, Response::Fixed),
            (NonZeroU32::new(2).unwrap(), Response::Fixed)
        ])
    );
}

#[test]
fn answer_lead_ignores_a_known_closed_finding() {
    let n1 = NonZeroU32::MIN;
    let n2 = NonZeroU32::new(2).unwrap();
    let (mut ledger, _) = ledger();
    let mut closed = ledger.entries()[0].clone();
    closed.number = n2;
    closed.status = FindingStatus::Resolved;
    ledger.entries.push(closed);

    assert_eq!(
        ledger.answer_lead("FINDING 1: FIXED\nFINDING 2: EXPLAINED — why", 1),
        Ok(vec![(n1, Response::Fixed)])
    );
    assert!(!ledger.disputes().unwrap().explanations.contains_key(&n2));
}
