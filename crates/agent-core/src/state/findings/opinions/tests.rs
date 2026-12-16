//! Persisted waiting, ownership, outcomes and one-shot enforcement.
use super::*;
use crate::review_findings::Finding;
use crate::state::RecordedFinding;

fn ledger(severity: Severity) -> Findings {
    Findings::new(vec![RecordedFinding {
        number: NonZeroU32::MIN,
        finding: Finding {
            severity,
            rule: "ERR-1".into(),
            place: "src/lib.rs:1".into(),
            text: "café defect".into(),
            check: "read path".into(),
        },
        reporter: "inv-codex".parse().unwrap(),
        pass: NonZeroU32::MIN,
        status: FindingStatus::Open,
    }])
    .unwrap()
}
fn request() -> OpinionRequest {
    OpinionRequest {
        pass: NonZeroU32::MIN,
        head: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap(),
        reason: "café branch is unreachable".to_owned().try_into().unwrap(),
    }
}

#[test]
fn records_each_outcome_once_and_persists_waiting_and_task_ownership() {
    for outcome in [Outcome::Confirmed, Outcome::NotConfirmed] {
        let mut ledger = ledger(Severity::Blocker);
        let n = NonZeroU32::MIN;
        let task: TaskId = "task-20261111-193007-k3x9".parse().unwrap();
        let by: InvestigatorName = "inv-opus".parse().unwrap();
        let report = OpinionReport {
            outcome,
            evidence: "read café.rs: branch is dead".to_owned().try_into().unwrap(),
        };
        assert_eq!(ledger.request_opinion(n, request()), Ok(()));
        assert_eq!(
            ledger.opinions().get(&n),
            Some(&SecondOpinion {
                request: request(),
                stage: OpinionStage::Waiting
            })
        );
        assert_eq!(
            serde_json::from_str::<Findings>(&serde_json::to_string(&ledger).unwrap()).unwrap(),
            ledger
        );
        assert_eq!(
            ledger.record_opinion(n, &task, report.clone()),
            Err(OpinionStateError { number: n })
        );
        assert_eq!(ledger.assign_opinion(n, by.clone(), task.clone()), Ok(()));
        assert_eq!(
            ledger.opinions()[&n].stage,
            OpinionStage::Assigned {
                investigator: by.clone(),
                task: task.clone()
            }
        );
        assert_eq!(
            ledger.record_opinion(n, &"task-20261111-193008-k3x9".parse().unwrap(), report.clone()),
            Err(OpinionStateError { number: n })
        );
        assert_eq!(ledger.record_opinion(n, &task, report.clone()), Ok(()));
        assert_eq!(
            ledger.opinions()[&n].stage,
            OpinionStage::Reported {
                investigator: by.clone(),
                task: task.clone(),
                report: report.clone()
            }
        );
        assert_eq!(
            ledger.entries()[0].status,
            if outcome == Outcome::Confirmed {
                FindingStatus::Open
            } else {
                FindingStatus::NotConfirmed
            }
        );
        assert_eq!(
            ledger.open(),
            if outcome == Outcome::Confirmed {
                vec![(n, Severity::Blocker)]
            } else {
                vec![]
            }
        );
        assert_eq!(
            ledger.request_opinion(n, request()),
            Err(OpinionStateError { number: n })
        );
        assert_eq!(
            ledger.record_opinion(n, &task, report),
            Err(OpinionStateError { number: n })
        );
        assert_eq!(ledger.assign_opinion(n, by, task), Err(OpinionStateError { number: n }));
        assert_eq!(
            serde_json::from_str::<Findings>(&serde_json::to_string(&ledger).unwrap()).unwrap(),
            ledger
        );
    }
}

#[test]
fn refuses_unknown_non_blocker_and_closed_findings_and_allows_pending_replacement() {
    for severity in [Severity::Major, Severity::Minor] {
        assert_eq!(
            ledger(severity).request_opinion(NonZeroU32::MIN, request()),
            Err(OpinionStateError {
                number: NonZeroU32::MIN
            })
        );
    }
    let mut ledger = ledger(Severity::Blocker);
    let absent = NonZeroU32::new(2).unwrap();
    let task = "task-20261111-193007-k3x9".parse().unwrap();
    assert_eq!(
        ledger.request_opinion(absent, request()),
        Err(OpinionStateError { number: absent })
    );
    assert_eq!(
        ledger.assign_opinion(absent, "inv-opus".parse().unwrap(), task),
        Err(OpinionStateError { number: absent })
    );
    ledger.entries.first_mut().unwrap().status = FindingStatus::Resolved;
    assert_eq!(
        ledger.request_opinion(NonZeroU32::MIN, request()),
        Err(OpinionStateError {
            number: NonZeroU32::MIN
        })
    );
    ledger.entries.first_mut().unwrap().status = FindingStatus::Open;
    assert_eq!(ledger.request_opinion(NonZeroU32::MIN, request()), Ok(()));
    for name in ["inv-opus", "inv-gemini"] {
        ledger
            .assign_opinion(
                NonZeroU32::MIN,
                name.parse().unwrap(),
                "task-20261111-193007-k3x9".parse().unwrap(),
            )
            .unwrap();
    }
    assert!(
        matches!(&ledger.opinions()[&NonZeroU32::MIN].stage, OpinionStage::Assigned { investigator, .. } if investigator.as_str() == "inv-gemini")
    );
}

#[test]
fn refuses_persisted_opinions_with_missing_findings_or_inconsistent_outcomes() {
    let n = NonZeroU32::MIN;
    let mut pending = ledger(Severity::Blocker);
    pending.request_opinion(n, request()).unwrap();
    let mut unknown = serde_json::to_value(&pending).unwrap();
    unknown["entries"] = serde_json::json!([]);
    let mut non_blocker = serde_json::to_value(&pending).unwrap();
    non_blocker["entries"][0]["finding"]["severity"] = serde_json::to_value(Severity::Major).unwrap();
    let mut closed_pending = serde_json::to_value(&pending).unwrap();
    closed_pending["entries"][0]["status"] = serde_json::json!("resolved");
    let task: TaskId = "task-20261111-193007-k3x9".parse().unwrap();
    pending
        .assign_opinion(n, "inv-opus".parse().unwrap(), task.clone())
        .unwrap();
    pending
        .record_opinion(
            n,
            &task,
            OpinionReport {
                outcome: Outcome::NotConfirmed,
                evidence: "no defect at this head".to_owned().try_into().unwrap(),
            },
        )
        .unwrap();
    let mut open_unconfirmed = serde_json::to_value(&pending).unwrap();
    open_unconfirmed["entries"][0]["status"] = serde_json::json!("open");
    let mut unsupported_closure = serde_json::to_value(&pending).unwrap();
    unsupported_closure["opinions"] = serde_json::json!({});
    for value in [
        unknown,
        non_blocker,
        closed_pending,
        open_unconfirmed,
        unsupported_closure,
    ] {
        let error = serde_json::from_value::<Findings>(value).expect_err("inconsistent opinion state must be refused");
        assert_eq!(error.classify(), serde_json::error::Category::Data);
    }
}

#[test]
fn accepts_atomic_opinion_answers_and_keeps_fixed_answers_after_reload() {
    use crate::review_response::opinion::Permission;
    let mut ledger = ledger(Severity::Blocker);
    let mut second = ledger.entries()[0].clone();
    second.number = NonZeroU32::new(2).unwrap();
    ledger.entries.push(second);
    ledger.disputes = Some(super::super::Disputes::default());
    let pass = NonZeroU32::MIN;
    let head = request().head;
    let before = ledger.clone();
    let error = ledger
        .answer_opinions(
            "FINDING 1: FIXED\nFINDING 2: SECOND OPINION — café",
            pass,
            &head,
            Permission::Disabled,
        )
        .unwrap_err();
    assert!(
        matches!(error, crate::review_response::opinion::OpinionError::Forbidden { number, .. } if number.get() == 2)
    );
    assert_eq!(ledger, before);
    ledger
        .answer_opinions(
            "FINDING 1: FIXED\nFINDING 2: SECOND OPINION — café",
            pass,
            &head,
            Permission::Enabled,
        )
        .unwrap();
    assert_eq!(ledger.fixed_answers(pass), [NonZeroU32::MIN].into());
    assert_eq!(
        ledger.opinions()[&NonZeroU32::new(2).unwrap()].request.reason.as_str(),
        "café"
    );
    let mut ledger: Findings = serde_json::from_str(&serde_json::to_string(&ledger).unwrap()).unwrap();
    assert_eq!(ledger.fixed_answers(pass), [NonZeroU32::MIN].into());
    let task: TaskId = "task-20261111-193007-k3x9".parse().unwrap();
    ledger
        .assign_opinion(NonZeroU32::new(2).unwrap(), "inv-opus".parse().unwrap(), task.clone())
        .unwrap();
    ledger
        .record_opinion(
            NonZeroU32::new(2).unwrap(),
            &task,
            OpinionReport {
                outcome: Outcome::Confirmed,
                evidence: "read branch".to_owned().try_into().unwrap(),
            },
        )
        .unwrap();
    assert!(matches!(
        ledger.answer_opinions("FINDING 2: SECOND OPINION — again", pass, &head, Permission::Enabled),
        Err(crate::review_response::opinion::OpinionError::Forbidden { .. })
    ));
    ledger
        .answer_opinions("FINDING 2: FIXED", pass, &head, Permission::Enabled)
        .unwrap();
    assert_eq!(
        ledger.fixed_answers(pass),
        [NonZeroU32::MIN, NonZeroU32::new(2).unwrap()].into()
    );
    assert_eq!(
        ledger.fixed_answers(NonZeroU32::new(2).unwrap()),
        std::collections::BTreeSet::default()
    );
}

#[test]
fn minor_findings_need_no_answer_and_their_opinion_requests_are_ignored() {
    use crate::review_response::opinion::{LeadAnswer, Permission};
    let mut ledger = ledger(Severity::Blocker);
    let mut minor = ledger.entries()[0].clone();
    minor.number = NonZeroU32::new(2).unwrap();
    minor.finding.severity = Severity::Minor;
    ledger.entries.push(minor);
    let pass = NonZeroU32::MIN;
    let head = request().head;
    let mut unanswered = ledger.clone();
    assert_eq!(
        ledger.answer_opinions(
            "FINDING 1: FIXED\nFINDING 2: SECOND OPINION — café",
            pass,
            &head,
            Permission::Enabled
        ),
        Ok(vec![(NonZeroU32::MIN, LeadAnswer::Fixed)])
    );
    assert_eq!(ledger.opinions().len(), 0);
    assert_eq!(
        unanswered.answer_opinions("FINDING 1: FIXED", pass, &head, Permission::Enabled),
        Ok(vec![(
            NonZeroU32::MIN,
            crate::review_response::opinion::LeadAnswer::Fixed
        )])
    );
}

#[test]
fn a_missing_opinion_reason_identifies_the_actual_response_line_atomically() {
    use crate::review_response::opinion::Permission;
    let mut ledger = ledger(Severity::Blocker);
    let mut second = ledger.entries()[0].clone();
    second.number = NonZeroU32::new(2).unwrap();
    ledger.entries.push(second);
    let before = ledger.clone();
    let error = ledger
        .answer_opinions(
            "Summary café\nFINDING 1: FIXED\nFINDING 2: SECOND OPINION — ",
            NonZeroU32::MIN,
            &request().head,
            Permission::Enabled,
        )
        .unwrap_err();
    assert_eq!(
        error,
        crate::review_response::opinion::OpinionError::MissingReason {
            number: NonZeroU32::new(2).unwrap(),
            line: 3,
        }
    );
    assert_eq!(ledger, before);
}

#[test]
fn failed_assignments_are_bounded_durable_and_reject_late_reports() {
    let mut ledger = ledger(Severity::Blocker);
    let number = NonZeroU32::MIN;
    ledger.request_opinion(number, request()).unwrap();
    let tasks: Vec<TaskId> = [
        "task-20261111-193007-k3x9",
        "task-20261111-193008-k3x9",
        "task-20261111-193009-k3x9",
    ]
    .into_iter()
    .map(|s| s.parse().unwrap())
    .collect();
    for (index, task) in tasks.iter().enumerate() {
        let name: InvestigatorName = format!("inv-r{index}").parse().unwrap();
        assert_eq!(
            ledger.assign_opinion_at(
                number,
                name.clone(),
                task.clone(),
                "2026-11-19T06:00:00Z".parse().unwrap()
            ),
            Ok(())
        );
        assert_eq!(ledger.opinion_attempts(number).len(), index + 1);
        assert_eq!(ledger.opinion_attempts(number).last().unwrap().investigator, name);
        if index > 0 {
            assert_eq!(
                ledger.fail_opinion(number, &tasks[index - 1], OpinionFailure::Failed),
                Err(OpinionStateError { number })
            );
            assert_eq!(
                ledger.record_opinion(
                    number,
                    &tasks[index - 1],
                    OpinionReport {
                        outcome: Outcome::Confirmed,
                        evidence: "late café report".to_owned().try_into().unwrap()
                    }
                ),
                Err(OpinionStateError { number })
            );
        }
        ledger.fail_opinion(number, task, OpinionFailure::Failed).unwrap();
        assert_eq!(
            ledger.fail_opinion(number, task, OpinionFailure::Failed),
            Err(OpinionStateError { number })
        );
        assert_eq!(
            serde_json::from_str::<Findings>(&serde_json::to_string(&ledger).unwrap()).unwrap(),
            ledger
        );
        assert_eq!(
            matches!(ledger.opinions()[&number].stage, OpinionStage::Waiting),
            index < 2
        );
    }
    assert_eq!(
        ledger.assign_opinion_at(
            number,
            "inv-fourth".parse().unwrap(),
            tasks[0].clone(),
            "2026-11-19T06:00:00Z".parse().unwrap()
        ),
        Err(OpinionStateError { number })
    );
    assert_eq!(ledger.mark_opinion_notice(number), Ok(true));
    assert_eq!(ledger.mark_opinion_notice(number), Ok(false));
}

#[test]
fn exhausted_assignments_reject_late_reports_and_invalid_persisted_attempts() {
    let mut findings = ledger(Severity::Blocker);
    let number = NonZeroU32::MIN;
    findings.request_opinion(number, request()).unwrap();
    for n in 1..=3 {
        let task: TaskId = format!("task-20261111-19300{n}-k3x9").parse().unwrap();
        findings
            .assign_opinion_at(
                number,
                format!("inv-{n}").parse().unwrap(),
                task.clone(),
                "2026-11-11T19:50:00Z".parse().unwrap(),
            )
            .unwrap();
        findings.fail_opinion(number, &task, OpinionFailure::Failed).unwrap();
    }
    let before = findings.clone();
    assert_eq!(
        findings.record_opinion(
            number,
            &"task-20261111-193003-k3x9".parse().unwrap(),
            OpinionReport {
                outcome: Outcome::Confirmed,
                evidence: "late café report".to_owned().try_into().unwrap()
            }
        ),
        Err(OpinionStateError { number })
    );
    assert_eq!(findings, before);
    let valid = serde_json::to_value(&findings).unwrap();
    let mut too_many = valid.clone();
    too_many["opinion_attempts"]["1"]
        .as_array_mut()
        .unwrap()
        .push(valid["opinion_attempts"]["1"][0].clone());
    let mut unknown = valid.clone();
    unknown["opinion_attempts"]["2"] = unknown["opinion_attempts"]["1"].clone();
    let mut repeated = valid.clone();
    repeated["opinion_attempts"]["1"][1] = repeated["opinion_attempts"]["1"][0].clone();
    let mut active_before_last = valid.clone();
    active_before_last["opinion_attempts"]["1"][0]["failure"] = serde_json::Value::Null;
    let mut wrong_owner = valid.clone();
    wrong_owner["opinion_attempts"]["1"][2]["task"] = serde_json::json!("task-20261111-193009-k3x9");
    let mut premature_hold = valid;
    premature_hold["opinion_attempts"]["1"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    for invalid in [
        too_many,
        unknown,
        repeated,
        active_before_last,
        wrong_owner,
        premature_hold,
    ] {
        assert_eq!(
            serde_json::from_value::<Findings>(invalid).unwrap_err().classify(),
            serde_json::error::Category::Data
        );
    }
}

#[test]
fn replacement_assignment_rejects_a_repeated_investigator_or_task_atomically() {
    let mut findings = ledger(Severity::Blocker);
    let number = NonZeroU32::MIN;
    findings.request_opinion(number, request()).unwrap();
    let at = "2026-11-11T19:50:00Z".parse().unwrap();
    let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    findings
        .assign_opinion_at(number, "inv-first".parse().unwrap(), task.clone(), at)
        .unwrap();
    findings.fail_opinion(number, &task, OpinionFailure::Failed).unwrap();
    let before = findings.clone();
    for (investigator, task) in [
        ("inv-first", "task-20261111-193002-k3x9"),
        ("inv-second", "task-20261111-193001-k3x9"),
    ] {
        assert_eq!(
            findings.assign_opinion_at(number, investigator.parse().unwrap(), task.parse().unwrap(), at),
            Err(OpinionStateError { number })
        );
        assert_eq!(findings, before);
    }
}

#[test]
fn a_legacy_hold_notice_does_not_suppress_the_final_bounded_notice() {
    let mut findings = ledger(Severity::Blocker);
    let number = NonZeroU32::MIN;
    findings.request_opinion(number, request()).unwrap();
    let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    findings
        .assign_opinion(number, "inv-first".parse().unwrap(), task.clone())
        .unwrap();
    assert_eq!(findings.mark_opinion_notice(number), Ok(true));
    findings
        .fail_opinion(number, &task, OpinionFailure::Interrupted)
        .unwrap();
    for n in 2..=3 {
        let task: TaskId = format!("task-20261111-19300{n}-k3x9").parse().unwrap();
        findings
            .assign_opinion_at(
                number,
                format!("inv-{n}").parse().unwrap(),
                task.clone(),
                "2026-11-11T19:50:00Z".parse().unwrap(),
            )
            .unwrap();
        findings.fail_opinion(number, &task, OpinionFailure::Failed).unwrap();
    }
    assert_eq!(findings.mark_opinion_notice(number), Ok(true));
    assert_eq!(findings.mark_opinion_notice(number), Ok(false));
}

/// A ledger of one Major finding with disputes on: the lead may explain it once.
fn major_ledger() -> Findings {
    let mut ledger = ledger(Severity::Major);
    ledger.disputes = Some(super::super::Disputes::default());
    ledger
}

#[test]
fn a_fixed_answer_is_replaced_by_an_explanation_in_the_same_pass_and_stays_so_after_reload() {
    use crate::review_response::opinion::{LeadAnswer, Permission};
    let mut ledger = major_ledger();
    let pass = NonZeroU32::new(2).unwrap();
    let head = request().head;
    ledger
        .answer_opinions("FINDING 1: FIXED", pass, &head, Permission::Enabled)
        .unwrap();
    assert_eq!(ledger.fixed_answers(pass), [NonZeroU32::MIN].into());

    let answers = ledger.answer_opinions(
        "FINDING 1: EXPLAINED — the case is covered",
        pass,
        &head,
        Permission::Enabled,
    );

    assert_eq!(
        answers,
        Ok(vec![(
            NonZeroU32::MIN,
            LeadAnswer::Explained("the case is covered".to_owned())
        )])
    );
    assert_eq!(ledger.fixed_answers(pass), std::collections::BTreeSet::default());
    let explanation = &ledger.disputes().unwrap().explanations[&NonZeroU32::MIN];
    assert_eq!(explanation.why, "the case is covered");
    assert_eq!(explanation.status, super::super::ExplanationStatus::Pending);
    let reloaded: Findings = serde_json::from_str(&serde_json::to_string(&ledger).unwrap()).unwrap();
    assert_eq!(reloaded, ledger);
    assert_eq!(reloaded.fixed_answers(pass), std::collections::BTreeSet::default());
}

#[test]
fn a_fixed_answer_may_be_given_twice_in_the_same_pass() {
    use crate::review_response::opinion::{LeadAnswer, Permission};
    let mut ledger = major_ledger();
    let pass = NonZeroU32::new(2).unwrap();
    let head = request().head;
    ledger
        .answer_opinions("FINDING 1: FIXED", pass, &head, Permission::Enabled)
        .unwrap();

    let answers = ledger.answer_opinions("FINDING 1: FIXED", pass, &head, Permission::Enabled);

    assert_eq!(answers, Ok(vec![(NonZeroU32::MIN, LeadAnswer::Fixed)]));
    assert_eq!(ledger.fixed_answers(pass), [NonZeroU32::MIN].into());
}

#[test]
fn a_finding_fixed_in_an_earlier_answer_need_not_be_answered_again() {
    use crate::review_response::opinion::{LeadAnswer, Permission};
    let mut ledger = major_ledger();
    let mut second = ledger.entries()[0].clone();
    second.number = NonZeroU32::new(2).unwrap();
    ledger.entries.push(second);
    let pass = NonZeroU32::MIN;
    let head = request().head;
    ledger
        .answer_opinions("FINDING 1: FIXED\nFINDING 2: FIXED", pass, &head, Permission::Enabled)
        .unwrap();

    let answers = ledger.answer_opinions("FINDING 2: FIXED", pass, &head, Permission::Enabled);

    assert_eq!(answers, Ok(vec![(NonZeroU32::new(2).unwrap(), LeadAnswer::Fixed)]));
    assert_eq!(
        ledger.fixed_answers(pass),
        [NonZeroU32::MIN, NonZeroU32::new(2).unwrap()].into()
    );
}

#[test]
fn findings_of_today_with_a_fixed_answer_load_unchanged() {
    let json = serde_json::json!({
        "entries": [{
            "number": 1,
            "finding": {
                "severity": "MAJOR",
                "rule": "ERR-1",
                "place": "src/lib.rs:1",
                "text": "café defect",
                "check": "read path"
            },
            "reporter": "inv-codex",
            "pass": 1,
            "status": "open"
        }],
        "fixed": { "2": [1] }
    });

    let ledger: Findings = serde_json::from_value(json).unwrap();

    assert_eq!(
        ledger.fixed_answers(NonZeroU32::new(2).unwrap()),
        [NonZeroU32::MIN].into()
    );
    assert_eq!(
        ledger.fixed_answers(NonZeroU32::MIN),
        std::collections::BTreeSet::default()
    );
}

#[test]
fn awaits_lead_answer_matches_answerable_finding_states() {
    use crate::review_response::opinion::Permission;
    use crate::state::ExplanationStatus;
    let number = NonZeroU32::MIN;
    let open = major_ledger();
    let mut pending = open.clone();
    pending
        .answer_opinions(
            "FINDING 1: EXPLAINED — covered by the contract",
            number,
            &request().head,
            Permission::Enabled,
        )
        .unwrap();
    let mut rejected = pending.clone();
    rejected
        .disputes_mut()
        .unwrap()
        .explanations
        .get_mut(&number)
        .unwrap()
        .status = ExplanationStatus::Rejected;
    let mut accepted = pending.clone();
    accepted
        .disputes_mut()
        .unwrap()
        .explanations
        .get_mut(&number)
        .unwrap()
        .status = ExplanationStatus::Accepted;
    let mut waiting = ledger(Severity::Blocker);
    waiting.request_opinion(number, request()).unwrap();
    let mut assigned = waiting.clone();
    let task: TaskId = "task-20261111-193007-k3x9".parse().unwrap();
    assigned
        .assign_opinion(number, "inv-opus".parse().unwrap(), task.clone())
        .unwrap();
    let mut confirmed = assigned.clone();
    confirmed
        .record_opinion(
            number,
            &task,
            OpinionReport {
                outcome: Outcome::Confirmed,
                evidence: "the branch remains reachable".to_owned().try_into().unwrap(),
            },
        )
        .unwrap();
    let mut not_confirmed = assigned.clone();
    not_confirmed
        .record_opinion(
            number,
            &task,
            OpinionReport {
                outcome: Outcome::NotConfirmed,
                evidence: "the branch is unreachable".to_owned().try_into().unwrap(),
            },
        )
        .unwrap();
    let mut resolved = open.clone();
    resolved.entries[0].status = FindingStatus::Resolved;

    for (condition, findings, expected) in [
        ("open major", open, true),
        ("pending explanation", pending, false),
        ("rejected explanation", rejected, true),
        ("accepted explanation", accepted, true),
        ("waiting opinion", waiting, false),
        ("assigned opinion", assigned, false),
        ("confirmed opinion", confirmed, true),
        ("not confirmed", not_confirmed, false),
        ("resolved", resolved, false),
        ("minor", ledger(Severity::Minor), true),
    ] {
        assert_eq!(findings.awaits_lead_answer(number), expected, "{condition}");
        assert!(
            !findings.awaits_lead_answer(NonZeroU32::new(2).unwrap()),
            "unknown: {condition}"
        );
    }
}

#[test]
fn an_accepted_finding_with_a_confirmed_opinion_is_kept_across_a_save() {
    let mut ledger = ledger(Severity::Blocker);
    let n = NonZeroU32::MIN;
    let task: TaskId = "task-20261111-193007-k3x9".parse().unwrap();
    let by: InvestigatorName = "inv-opus".parse().unwrap();
    let report = OpinionReport {
        outcome: Outcome::Confirmed,
        evidence: "read café.rs: branch is live".to_owned().try_into().unwrap(),
    };
    assert_eq!(ledger.request_opinion(n, request()), Ok(()));
    assert_eq!(ledger.assign_opinion(n, by, task.clone()), Ok(()));
    assert_eq!(ledger.record_opinion(n, &task, report), Ok(()));
    let mut accepted = crate::review_response::opinion::HumanAcceptances::default();
    accepted.insert(NonZeroU32::new(8).unwrap(), n);

    let answers = ledger.answer_opinions_accepting(
        "FINDING 1: ACCEPTED — questions-8: known limitation",
        NonZeroU32::MIN,
        &request().head,
        crate::review_response::opinion::Permission::Disabled,
        &accepted,
    );

    assert!(answers.is_ok(), "{answers:?}");
    let saved = serde_json::to_string(&ledger).unwrap();
    let restored: Findings = serde_json::from_str(&saved).expect("the ledger reloads after the acceptance");
    assert_eq!(restored.entries()[0].status, FindingStatus::AcceptedByHuman);
}

#[test]
fn a_fix_response_that_answers_a_resolved_minor_finding_is_accepted() {
    use crate::review_response::opinion::{LeadAnswer, Permission};
    let n1 = NonZeroU32::MIN;
    let n2 = NonZeroU32::new(2).unwrap();
    let mut ledger = ledger(Severity::Blocker);
    let mut entry2 = ledger.entries()[0].clone();
    entry2.number = n2;
    entry2.finding.severity = Severity::Minor;
    entry2.status = FindingStatus::Resolved;
    ledger.entries.push(entry2);

    let answers = ledger.answer_opinions(
        "FINDING 1: FIXED\nFINDING 2 (MINOR): EXPLAINED — café",
        n1,
        &request().head,
        Permission::Enabled,
    );

    assert_eq!(answers, Ok(vec![(n1, LeadAnswer::Fixed)]));
    assert_eq!(ledger.entries()[1].status, FindingStatus::Resolved);
    assert!(
        ledger
            .disputes()
            .is_none_or(|disputes| !disputes.explanations.contains_key(&n2))
    );
}

#[test]
fn an_answer_to_a_finding_waiting_for_an_opinion_is_ignored() {
    use crate::review_response::opinion::{LeadAnswer, Permission};
    let n1 = NonZeroU32::MIN;
    let n2 = NonZeroU32::new(2).unwrap();
    let mut ledger = ledger(Severity::Blocker);
    let mut entry2 = ledger.entries()[0].clone();
    entry2.number = n2;
    ledger.entries.push(entry2);
    assert_eq!(ledger.request_opinion(n2, request()), Ok(()));

    let answers = ledger.answer_opinions(
        "FINDING 1: FIXED\nFINDING 2: FIXED",
        n1,
        &request().head,
        Permission::Enabled,
    );

    assert_eq!(answers, Ok(vec![(n1, LeadAnswer::Fixed)]));
}

#[test]
fn a_number_no_finding_has_is_still_unknown() {
    use crate::review_findings::AnswerMistake;
    use crate::review_response::opinion::{OpinionError, Permission};
    let n1 = NonZeroU32::MIN;
    let n2 = NonZeroU32::new(2).unwrap();
    let n9 = NonZeroU32::new(9).unwrap();
    let mut ledger = ledger(Severity::Blocker);
    let mut entry2 = ledger.entries()[0].clone();
    entry2.number = n2;
    ledger.entries.push(entry2);

    let err = ledger
        .answer_opinions(
            "FINDING 1: FIXED\nFINDING 9: FIXED",
            n1,
            &request().head,
            Permission::Enabled,
        )
        .unwrap_err();

    assert!(matches!(
        err,
        OpinionError::Response(ref response)
            if response.detail.mistake == AnswerMistake::UnknownNumber
                && response.detail.number == Some(n9)
    ));
}
