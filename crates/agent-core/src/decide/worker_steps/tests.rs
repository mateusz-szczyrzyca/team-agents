use super::*;
use crate::plan::parse_plan;

#[test]
fn automatic_assignment_skips_refused_and_missing_out_requests() {
    let plan = plan_with(&format!("{}{}{}", eligible("1.1"), eligible("1.2"), eligible("1.3")));
    let source = plan.to_text();
    let now = time("2026-12-06T14:00:00Z");
    let record = WorkerSteps {
        steps: [(
            step("1.1"),
            WorkerStep::Out {
                request: request(1, "1.1", RequestStatus::Running).id,
                given: now,
            },
        )]
        .into(),
    };
    let refused = RefusedSteps {
        plan: source.clone(),
        steps: [step("1.2")].into(),
    };
    assert_eq!(
        next_assignment(&plan, &source, &record, &[], &refused, 2),
        Some(step("1.3"))
    );
    assert_eq!(
        next_assignment(&plan, "changed", &record, &[], &refused, 2),
        Some(step("1.2"))
    );
}

#[test]
fn automatic_assignment_recovers_bus_request_without_overwriting_hand_back() {
    let now = time("2026-12-06T14:00:00Z");
    let mut record = WorkerSteps {
        steps: [(
            step("1.2"),
            WorkerStep::HandedBack {
                at: now,
                why: HandBack::NoWorker,
            },
        )]
        .into(),
    };
    let requests = [
        request(1, "1.1", RequestStatus::Queued),
        request(2, "1.2", RequestStatus::Done),
    ];
    assert!(recover_assignments(&mut record, &requests, now));
    assert_eq!(
        record.steps.get(&step("1.1")),
        Some(&WorkerStep::Out {
            request: requests[0].id,
            given: now
        })
    );
    assert_eq!(
        record.steps.get(&step("1.2")),
        Some(&WorkerStep::HandedBack {
            at: now,
            why: HandBack::NoWorker
        })
    );
    assert!(!recover_assignments(&mut record, &requests, now));
}

#[test]
fn automatic_assignment_waits_once_per_cause_and_keeps_first_timestamp() {
    let first = time("2026-12-06T14:00:00Z");
    let later = time("2026-12-06T14:01:00Z");
    let mut record = WorkerSteps::default();
    assert!(record_waiting(&mut record, step("1.1"), "no_free_worker", first));
    assert!(!record_waiting(&mut record, step("1.1"), "no_free_worker", later));
    assert!(record_waiting(&mut record, step("1.1"), "unrated_result", later));
    assert_eq!(
        record.steps.get(&step("1.1")),
        Some(&WorkerStep::Waiting {
            since: first,
            last_refusal: "unrated_result".to_owned()
        })
    );
}

fn step(raw: &str) -> StepId {
    raw.parse().unwrap()
}

fn time(raw: &str) -> Timestamp {
    raw.parse().unwrap()
}

fn request(number: u64, step_id: &str, status: RequestStatus) -> TaskRequest {
    TaskRequest {
        id: RequestId(NonZeroU64::new(number).unwrap()),
        step: Some(step(step_id)),
        status,
    }
}

fn plan_with(body: &str) -> Plan {
    parse_plan(&format!("1. Work\n{body}")).unwrap()
}

fn eligible(id: &str) -> String {
    format!("[ ] {id} Update café\n    By: worker\n    Files: docs/guide.md\n    Check: exists docs/guide.md\n")
}

fn unmarked(id: &str, files: &str, check: Option<&str>) -> String {
    let check_line = check.map_or_else(String::new, |path| format!("    Check: exists {path}\n"));
    format!("[ ] {id} Update café\n    Files: {files}\n{check_line}")
}

fn worker_paths(patterns: &[&str]) -> PathPatterns {
    let parsed = patterns
        .iter()
        .map(|pattern| pattern.parse().unwrap())
        .collect::<Vec<crate::repo_path::PathPattern>>();
    PathPatterns::try_from(parsed).unwrap()
}

#[test]
fn an_unmarked_step_of_worker_paths_is_chosen() {
    let plan = plan_with(&unmarked("1.1", "README.md, docs/a.md", Some("docs/a.md")));
    let patterns = worker_paths(&["README.md", "docs/"]);
    let record = WorkerSteps::default();

    assert_eq!(
        (
            next_step_with_paths(&plan, &record, &[], 2, &patterns),
            next_assignment_with_paths(
                &plan,
                &plan.to_text(),
                &record,
                &[],
                &RefusedSteps::default(),
                2,
                &patterns,
            ),
        ),
        (Some(step("1.1")), Some(step("1.1")))
    );
}

#[test]
fn an_unmarked_step_with_a_file_outside_worker_paths_is_not_chosen() {
    let plan = plan_with(&unmarked("1.1", "README.md, docs/a.md, crates/x.rs", Some("README.md")));

    assert_eq!(
        next_step_with_paths(
            &plan,
            &WorkerSteps::default(),
            &[],
            2,
            &worker_paths(&["README.md", "docs/"])
        ),
        None
    );
}

#[test]
fn no_worker_paths_keeps_unmarked_steps_with_the_holder() {
    let plan = plan_with(&unmarked("1.1", "README.md", Some("README.md")));

    assert_eq!(
        next_step_with_paths(&plan, &WorkerSteps::default(), &[], 2, &PathPatterns::default()),
        None
    );
}

#[test]
fn an_unmarked_step_of_worker_paths_without_a_check_is_not_chosen() {
    let plan = plan_with(&unmarked("1.1", "README.md", None));

    assert_eq!(
        next_step_with_paths(&plan, &WorkerSteps::default(), &[], 2, &worker_paths(&["README.md"])),
        None
    );
}

#[test]
fn a_handed_back_unmarked_step_is_not_chosen_again() {
    let plan = plan_with(&unmarked("1.1", "README.md", Some("README.md")));
    let record = WorkerSteps {
        steps: [(
            step("1.1"),
            WorkerStep::HandedBack {
                at: time("2026-12-06T10:00:00Z"),
                why: HandBack::NoWorker,
            },
        )]
        .into(),
    };

    assert_eq!(
        next_step_with_paths(&plan, &record, &[], 2, &worker_paths(&["README.md"])),
        None
    );
}

#[test]
fn next_step_chooses_first_eligible_step_in_plan_order() {
    let plan = plan_with(&format!("[ ] 1.1 Holder step\n{}{}", eligible("1.9"), eligible("1.2")));
    assert_eq!(next_step(&plan, &WorkerSteps::default(), &[], 2), Some(step("1.9")));
}

#[test]
fn next_step_refuses_each_ineligible_condition() {
    let ordinary = eligible("1.1");
    for body in [
        ordinary.replace("[ ]", "[x]"),
        ordinary.replace("[ ]", "[>]"),
        ordinary.replace("[ ]", "[-]") + "    Reason to stop.\n",
        ordinary.replace("    By: worker\n", ""),
        ordinary.replace("    Files: docs/guide.md\n", ""),
        ordinary.replace("exists docs/guide.md", "reviewer"),
        ordinary.replace("    Check: exists docs/guide.md\n", ""),
        format!("{ordinary}    After: 1.2\n[ ] 1.2 Dependency\n"),
        format!("{ordinary}    After: 1.2, 1.3\n[x] 1.2 Done\n[ ] 1.3 Pending\n"),
    ] {
        assert_eq!(
            next_step(&plan_with(&body), &WorkerSteps::default(), &[], 2),
            None,
            "{body}"
        );
    }
    for status in [RequestStatus::Queued, RequestStatus::Starting, RequestStatus::Running] {
        assert_eq!(
            next_step(
                &plan_with(&ordinary),
                &WorkerSteps::default(),
                &[request(1, "1.1", status)],
                2
            ),
            None
        );
    }
    let record = WorkerSteps {
        steps: BTreeMap::from([(
            step("1.1"),
            WorkerStep::HandedBack {
                at: time("2026-12-06T10:00:00Z"),
                why: HandBack::NoWorker,
            },
        )]),
    };
    assert_eq!(next_step(&plan_with(&ordinary), &record, &[], 2), None);
}

#[test]
fn next_step_allows_finished_dependencies_and_waiting_or_finished_requests() {
    let plan = plan_with(&format!("{}    After: 1.2\n[x] 1.2 Dependency\n", eligible("1.1")));
    let record = WorkerSteps {
        steps: BTreeMap::from([(
            step("1.1"),
            WorkerStep::Waiting {
                since: time("2026-12-06T10:00:00Z"),
                last_refusal: "no worker".into(),
            },
        )]),
    };
    for requests in [
        vec![],
        vec![request(1, "1.1", RequestStatus::Failed)],
        vec![TaskRequest {
            step: None,
            ..request(1, "1.1", RequestStatus::Running)
        }],
    ] {
        assert_eq!(next_step(&plan, &record, &requests, 2), Some(step("1.1")));
    }
    assert_eq!(next_step(&plan_with(""), &record, &[], 2), None);
}

#[test]
fn next_step_counts_only_out_records_with_unfinished_requests() {
    let plan = plan_with(&eligible("1.3"));
    let record = WorkerSteps {
        steps: [1, 2]
            .into_iter()
            .map(|number| {
                let req = request(number, &format!("1.{number}"), RequestStatus::Running);
                (
                    req.step.unwrap(),
                    WorkerStep::Out {
                        request: req.id,
                        given: time("2026-12-06T10:00:00Z"),
                    },
                )
            })
            .collect(),
    };
    let running = [
        request(1, "1.1", RequestStatus::Running),
        request(2, "1.2", RequestStatus::Queued),
    ];
    assert_eq!(next_step(&plan, &record, &running, 2), None);
    assert_eq!(next_step(&plan, &record, &running, 0), None);
    assert_eq!(next_step(&plan, &record, &running, 3), Some(step("1.3")));
    assert_eq!(
        next_step(&plan, &record, &[request(1, "1.1", RequestStatus::Done), running[1]], 2),
        Some(step("1.3"))
    );
    assert_eq!(
        next_step(&plan, &record, &[request(1, "1.1", RequestStatus::Failed)], 2),
        Some(step("1.3"))
    );
    assert_eq!(
        next_step(&plan, &WorkerSteps::default(), &running, 2),
        Some(step("1.3"))
    );
}

#[test]
fn request_for_preserves_the_step_instructions_and_removes_control_lines() {
    let plan = plan_with(
        "[x] 1.1 Outline\n[ ] 1.2 Write café guide\n    By: worker\n    For: R1\n    After: 1.1\n    Keep the café example.\n    By: holder\n    Files: docs/guide.md, docs/café.md\n    Check: exists docs/guide.md\n",
    );
    assert_eq!(
        request_for(
            &plan,
            plan.step(&step("1.2")).unwrap(),
            "1.2: Guide",
            Path::new("/tmp/worktree")
        ),
        StepRequestText {
            goal: "Step 1.2 of item 1.2: Guide: Write café guide".into(),
            workdir: PathBuf::from("/tmp/worktree"),
            steps: "Keep the café example.".into(),
            returns: "Commit the files of the Files: line; say in one line what you changed".into(),
            files: vec!["docs/guide.md".parse().unwrap(), "docs/café.md".parse().unwrap()],
            check: Some(Check::Exists("docs/guide.md".parse().unwrap())),
            doing: "Write café guide".into(),
        }
    );
}

#[test]
fn hand_back_waits_until_the_deadline_and_zero_disables_it() {
    let record = WorkerSteps {
        steps: BTreeMap::from([(
            step("1.1"),
            WorkerStep::Waiting {
                since: time("2026-12-06T10:00:00Z"),
                last_refusal: "no worker".into(),
            },
        )]),
    };
    for (now, limit, expected) in [
        ("2026-12-06T10:29:59Z", 30, None),
        ("2026-12-06T10:30:00Z", 30, Some(HandBack::NoWorker)),
        ("2026-12-06T11:00:00Z", 0, None),
        ("2026-12-06T09:00:00Z", 30, None),
        ("2026-12-06T11:00:00Z", u64::MAX, None),
    ] {
        assert_eq!(hand_back(&record, step("1.1"), time(now), limit, &[]), expected);
    }
    assert_eq!(
        hand_back(&record, step("1.9"), time("2026-12-06T11:00:00Z"), 30, &[]),
        None
    );
}

#[test]
fn hand_back_uses_the_last_request_failure_and_does_not_return_a_step_twice() {
    let now = time("2026-12-06T10:00:00Z");
    let req = request(2, "1.1", RequestStatus::Failed);
    let record = WorkerSteps {
        steps: BTreeMap::from([(
            step("1.1"),
            WorkerStep::Out {
                request: req.id,
                given: now,
            },
        )]),
    };
    assert_eq!(
        hand_back(&record, step("1.1"), now, 0, &[req]),
        Some(HandBack::TriesFailed)
    );
    for status in [
        RequestStatus::Queued,
        RequestStatus::Starting,
        RequestStatus::Running,
        RequestStatus::Done,
        RequestStatus::Unclear,
    ] {
        assert_eq!(
            hand_back(
                &record,
                step("1.1"),
                now,
                30,
                &[request(1, "1.1", RequestStatus::Failed), request(3, "1.1", status)]
            ),
            None
        );
    }
    assert_eq!(
        hand_back(
            &record,
            step("1.1"),
            now,
            30,
            &[
                req,
                request(9, "1.2", RequestStatus::Done),
                request(1, "1.1", RequestStatus::Done)
            ]
        ),
        Some(HandBack::TriesFailed)
    );
    let returned = WorkerSteps {
        steps: BTreeMap::from([(
            step("1.1"),
            WorkerStep::HandedBack {
                at: now,
                why: HandBack::TriesFailed,
            },
        )]),
    };
    assert_eq!(hand_back(&returned, step("1.1"), now, 30, &[req]), None);
}

#[test]
fn worker_steps_round_trip_every_state_and_refuse_unknown_fields_or_states() {
    let record = WorkerSteps {
        steps: BTreeMap::from([
            (
                step("1.1"),
                WorkerStep::Waiting {
                    since: time("2026-12-06T10:00:00Z"),
                    last_refusal: "no café worker".into(),
                },
            ),
            (
                step("1.2"),
                WorkerStep::Out {
                    request: request(1, "1.2", RequestStatus::Running).id,
                    given: time("2026-12-06T10:00:00Z"),
                },
            ),
            (
                step("1.3"),
                WorkerStep::HandedBack {
                    at: time("2026-12-06T10:00:00Z"),
                    why: HandBack::NoWorker,
                },
            ),
            (
                step("1.4"),
                WorkerStep::HandedBack {
                    at: time("2026-12-06T10:00:00Z"),
                    why: HandBack::TriesFailed,
                },
            ),
        ]),
    };
    assert_eq!(
        serde_json::from_str::<WorkerSteps>(&serde_json::to_string(&record).unwrap()).unwrap(),
        record
    );
    assert_eq!(
        serde_json::from_str::<WorkerSteps>(r#"{"steps":{}}"#).unwrap(),
        WorkerSteps::default()
    );
    for text in [
        r#"{"steps":{},"extra":true}"#,
        r#"{"steps":{"1.1":{"state":"waiting","since":"2026-12-06T10:00:00Z","last_refusal":"none","extra":true}}}"#,
        r#"{"steps":{"1.1":{"state":"unknown"}}}"#,
        r#"{"steps":{"word":{"state":"waiting","since":"2026-12-06T10:00:00Z","last_refusal":"none"}}}"#,
        r#"{"steps":{"1.1":{"state":"out","request":0,"given":"2026-12-06T10:00:00Z"}}}"#,
    ] {
        assert!(
            serde_json::from_str::<WorkerSteps>(text).unwrap_err().is_data(),
            "{text}"
        );
    }
}

#[test]
fn next_step_refuses_done_requests_until_the_holder_updates_the_plan() {
    let plan = plan_with(&eligible("1.1"));
    let requests = [
        request(1, "1.1", RequestStatus::Done),
        request(2, "1.1", RequestStatus::Failed),
    ];
    assert_eq!(next_step(&plan, &WorkerSteps::default(), &requests, 2), None);
}

#[test]
fn next_step_refuses_unclear_requests_until_the_holder_updates_the_plan() {
    let plan = plan_with(&eligible("1.1"));
    let requests = [request(1, "1.1", RequestStatus::Unclear)];
    assert_eq!(next_step(&plan, &WorkerSteps::default(), &requests, 2), None);
}

#[test]
fn next_step_allows_failed_requests_until_hand_back_returns_the_step() {
    let plan = plan_with(&eligible("1.1"));
    let requests = [request(1, "1.1", RequestStatus::Failed)];
    assert_eq!(
        next_step(&plan, &WorkerSteps::default(), &requests, 2),
        Some(step("1.1"))
    );
}

#[test]
fn request_for_uses_the_action_when_the_note_contains_only_control_lines() {
    let plan = plan_with(&eligible("1.1"));
    let step = plan.step(&step("1.1")).unwrap();
    assert_eq!(
        request_for(&plan, step, "Write files", Path::new("/tmp/worktree")).steps,
        step.title()
    );
}

#[test]
fn finished_requests_do_not_reset_the_first_waiting_timestamp_during_recovery() {
    let first = time("2026-12-06T14:00:00Z");
    let later = time("2026-12-06T14:01:00Z");
    for status in [RequestStatus::Done, RequestStatus::Failed, RequestStatus::Unclear] {
        let mut record = WorkerSteps::default();
        assert!(record_waiting(&mut record, step("1.1"), "no_free_worker", first));
        let before = record.clone();
        assert!(!recover_assignments(&mut record, &[request(1, "1.1", status)], later));
        assert_eq!(record, before);
    }
}

#[test]
fn holder_notices_are_pending_only_for_unannounced_out_requests() {
    let now = time("2026-12-06T14:00:00Z");
    let id = request(1, "1.1", RequestStatus::Queued).id;
    let mut record = WorkerSteps::default();
    assert!(record_waiting(&mut record, step("1.2"), "no_free_worker", now));
    record.steps.insert(
        step("1.1"),
        WorkerStep::Out {
            request: id,
            given: now,
        },
    );
    let mut notices = WorkerStepNotices::default();
    assert_eq!(pending_notices(&record, &notices), vec![(step("1.1"), id)]);
    notices.requests.insert(step("1.1"), id);
    assert_eq!(pending_notices(&record, &notices), vec![]);
    let newer = request(2, "1.1", RequestStatus::Queued).id;
    record.steps.insert(
        step("1.1"),
        WorkerStep::Out {
            request: newer,
            given: now,
        },
    );
    assert_eq!(pending_notices(&record, &notices), vec![(step("1.1"), newer)]);
}

#[test]
fn automatic_recovery_preserves_explicit_delegation_without_a_harness_claim() {
    let now = time("2026-12-06T14:00:00Z");
    let requests = [request(1, "1.1", RequestStatus::Queued)];
    let mut record = WorkerSteps::default();
    assert!(!recover_claimed_assignments(
        &mut record,
        &BTreeSet::new(),
        &requests,
        now
    ));
    assert_eq!(record, WorkerSteps::default());
}

#[test]
fn automatic_recovery_adopts_claimed_requests_after_an_interrupted_record_write() {
    let now = time("2026-12-06T14:00:00Z");
    let requests = [request(1, "1.1", RequestStatus::Queued)];
    let mut record = WorkerSteps::default();
    assert!(recover_claimed_assignments(
        &mut record,
        &[step("1.1")].into(),
        &requests,
        now
    ));
    assert_eq!(
        record.steps.get(&step("1.1")),
        Some(&WorkerStep::Out {
            request: requests[0].id,
            given: now
        })
    );
}

#[test]
fn automatic_recovery_keeps_tracking_old_records_without_a_claim_sidecar() {
    let now = time("2026-12-06T14:00:00Z");
    let requests = [request(2, "1.1", RequestStatus::Queued)];
    let mut record = WorkerSteps {
        steps: [(
            step("1.1"),
            WorkerStep::Out {
                request: request(1, "1.1", RequestStatus::Failed).id,
                given: now,
            },
        )]
        .into(),
    };
    assert!(recover_claimed_assignments(
        &mut record,
        &BTreeSet::new(),
        &requests,
        now
    ));
    assert_eq!(
        record.steps.get(&step("1.1")),
        Some(&WorkerStep::Out {
            request: requests[0].id,
            given: now
        })
    );
}

#[test]
fn automatic_recovery_does_not_adopt_explicit_requests_for_waiting_steps() {
    let now = time("2026-12-06T14:00:00Z");
    let requests = [request(1, "1.1", RequestStatus::Queued)];
    let mut record = WorkerSteps::default();
    record_waiting(&mut record, step("1.1"), "no_free_worker", now);
    let before = record.clone();

    assert!(!recover_claimed_assignments(
        &mut record,
        &BTreeSet::new(),
        &requests,
        now
    ));
    assert_eq!(record, before);
}

#[test]
fn hand_back_prepares_exact_reasons_and_recovers_pending_record() {
    let since = time("2026-12-06T14:00:00Z");
    let now = time("2026-12-06T14:30:00Z");
    let failed = request(7, "1.2", RequestStatus::Failed);
    let mut record = WorkerSteps {
        steps: [
            (
                step("1.1"),
                WorkerStep::Waiting {
                    since,
                    last_refusal: "no_free_worker".into(),
                },
            ),
            (
                step("1.2"),
                WorkerStep::Out {
                    request: failed.id,
                    given: since,
                },
            ),
        ]
        .into(),
    };
    let original = record.clone();
    let mut returns = WorkerStepReturns::default();
    assert!(prepare_returns(&mut record, &mut returns, now, 30, &[failed]));
    assert_eq!(
        returns.notices,
        [
            (
                step("1.1"),
                ReturnNotice {
                    at: now,
                    why: HandBack::NoWorker,
                    reason: "no worker was free for 30 minutes (last answer: no_free_worker)".into(),
                    delivery: ReturnDelivery::Pending
                }
            ),
            (
                step("1.2"),
                ReturnNotice {
                    at: now,
                    why: HandBack::TriesFailed,
                    reason: "two workers' results were wrong — read the result messages of request H7".into(),
                    delivery: ReturnDelivery::Pending
                }
            ),
        ]
        .into()
    );
    assert_eq!(
        record.steps,
        [
            (
                step("1.1"),
                WorkerStep::HandedBack {
                    at: now,
                    why: HandBack::NoWorker
                }
            ),
            (
                step("1.2"),
                WorkerStep::HandedBack {
                    at: now,
                    why: HandBack::TriesFailed
                }
            ),
        ]
        .into()
    );
    assert!(!prepare_returns(&mut record, &mut returns, now, 30, &[failed]));
    let mut interrupted = original;
    assert!(prepare_returns(
        &mut interrupted,
        &mut returns,
        time("2026-12-06T15:00:00Z"),
        0,
        &[]
    ));
    assert_eq!(interrupted, record);
    for notice in returns.notices.values_mut() {
        notice.delivery = ReturnDelivery::Sent;
    }
    let delivered = returns.clone();
    assert!(!prepare_returns(&mut record, &mut returns, now, 30, &[failed]));
    assert_eq!(returns, delivered);
}

#[test]
fn hand_back_zero_deadline_and_unfinished_request_do_not_prepare_notices() {
    let now = time("2026-12-06T14:30:00Z");
    let running = request(2, "1.2", RequestStatus::Running);
    let mut record = WorkerSteps {
        steps: [
            (
                step("1.1"),
                WorkerStep::Waiting {
                    since: time("2026-12-05T14:00:00Z"),
                    last_refusal: "unrated_result".into(),
                },
            ),
            (
                step("1.2"),
                WorkerStep::Out {
                    request: running.id,
                    given: now,
                },
            ),
        ]
        .into(),
    };
    let original = record.clone();
    let mut returns = WorkerStepReturns::default();
    assert!(!prepare_returns(&mut record, &mut returns, now, 0, &[running]));
    assert_eq!(record, original);
    assert_eq!(returns, WorkerStepReturns::default());
}

#[test]
fn hand_back_protocol_retains_old_record_and_new_pending_notice() {
    let record: WorkerSteps = serde_json::from_str(
        r#"{"steps":{"1.1":{"state":"handed_back","at":"2026-12-06T14:30:00Z","why":"no_worker"}}}"#,
    )
    .unwrap();
    assert_eq!(
        record.steps.get(&step("1.1")),
        Some(&WorkerStep::HandedBack {
            at: time("2026-12-06T14:30:00Z"),
            why: HandBack::NoWorker
        })
    );
    let mut returns = WorkerStepReturns::default();
    let mut waiting = WorkerSteps {
        steps: [(
            step("1.2"),
            WorkerStep::Waiting {
                since: time("2026-12-06T14:00:00Z"),
                last_refusal: "no_free_worker".into(),
            },
        )]
        .into(),
    };
    assert!(prepare_returns(
        &mut waiting,
        &mut returns,
        time("2026-12-06T14:30:00Z"),
        30,
        &[]
    ));
    let encoded = serde_json::to_string(&returns).unwrap();
    assert_eq!(serde_json::from_str::<WorkerStepReturns>(&encoded).unwrap(), returns);
}

#[test]
fn hand_back_waiting_deadline_ignores_every_non_failed_latest_request() {
    let since = time("2026-12-06T14:00:00Z");
    let now = time("2026-12-06T14:30:00Z");
    let record = WorkerSteps {
        steps: [(
            step("1.1"),
            WorkerStep::Waiting {
                since,
                last_refusal: "no_free_worker".into(),
            },
        )]
        .into(),
    };
    for status in [
        RequestStatus::Queued,
        RequestStatus::Starting,
        RequestStatus::Running,
        RequestStatus::Done,
        RequestStatus::Unclear,
    ] {
        let requests = [
            request(3, "1.1", status),
            request(1, "1.1", RequestStatus::Failed),
            request(9, "1.2", RequestStatus::Failed),
        ];
        assert_eq!(hand_back(&record, step("1.1"), now, 30, &requests), None, "{status:?}");
        let mut current = record.clone();
        let mut returns = WorkerStepReturns::default();
        assert!(
            !prepare_returns(&mut current, &mut returns, now, 30, &requests),
            "{status:?}"
        );
        assert_eq!(current, record, "{status:?}");
        assert_eq!(returns, WorkerStepReturns::default(), "{status:?}");
    }
}

/// Supplies the open plan used by the frozen pre-plan-input regression cases.
fn prepare_returns(
    record: &mut WorkerSteps,
    returns: &mut WorkerStepReturns,
    now: Timestamp,
    wait_minutes: u64,
    requests: &[TaskRequest],
) -> bool {
    let plan = plan_with(&format!("{}{}", eligible("1.1"), eligible("1.2")));
    super::prepare_returns(&plan, record, returns, now, wait_minutes, requests)
}

#[test]
fn hand_back_only_prepares_new_notices_for_current_todo_steps() {
    let since = time("2026-12-06T14:00:00Z");
    let now = time("2026-12-06T14:30:00Z");
    let failed = request(1, "1.1", RequestStatus::Failed);
    for body in [
        eligible("1.1").replace("[ ]", "[x]"),
        eligible("1.1").replace("[ ]", "[-]"),
        eligible("1.1").replace("[ ]", "[>]"),
        eligible("1.2").replace("[ ]", "[x]"),
    ] {
        let plan = plan_with(&body);
        for (state, requests) in [
            (
                WorkerStep::Waiting {
                    since,
                    last_refusal: "no_free_worker".into(),
                },
                Vec::new(),
            ),
            (
                WorkerStep::Out {
                    given: since,
                    request: failed.id,
                },
                vec![failed],
            ),
        ] {
            let mut record = WorkerSteps {
                steps: [(step("1.1"), state)].into(),
            };
            let original = record.clone();
            let mut returns = WorkerStepReturns::default();

            assert!(
                !super::prepare_returns(&plan, &mut record, &mut returns, now, 30, &requests),
                "{body}"
            );

            assert_eq!(record, original, "{body}");
            assert_eq!(returns, WorkerStepReturns::default(), "{body}");
        }
    }
}

#[test]
fn hand_back_replays_committed_pending_decisions_after_the_plan_changes() {
    let since = time("2026-12-06T14:00:00Z");
    let at = time("2026-12-06T14:30:00Z");
    let mut record = WorkerSteps {
        steps: [(
            step("1.1"),
            WorkerStep::Waiting {
                since,
                last_refusal: "no_free_worker".into(),
            },
        )]
        .into(),
    };
    let notice = ReturnNotice {
        at,
        why: HandBack::NoWorker,
        reason: "no worker was free for 30 minutes (last answer: no_free_worker)".into(),
        delivery: ReturnDelivery::Pending,
    };
    let mut returns = WorkerStepReturns {
        notices: [(step("1.1"), notice)].into(),
    };
    let committed = returns.clone();
    let plan = plan_with("[x] 1.2 A different completed step\n");

    assert!(super::prepare_returns(
        &plan,
        &mut record,
        &mut returns,
        time("2026-12-06T15:00:00Z"),
        0,
        &[]
    ));

    assert_eq!(
        record.steps,
        [(
            step("1.1"),
            WorkerStep::HandedBack {
                at,
                why: HandBack::NoWorker
            }
        )]
        .into()
    );
    assert_eq!(returns, committed);
}

/// The request number `number` as the floor stores it.
fn request_id(number: u64) -> RequestId {
    RequestId(NonZeroU64::new(number).unwrap())
}

#[test]
fn an_empty_floor_admits_every_request() {
    assert!(RequestFloor::default().admits(request_id(1)));
}

#[test]
fn a_floor_admits_only_later_requests() {
    let floor = RequestFloor {
        request: Some(request_id(4)),
    };
    assert!(!floor.admits(request_id(3)));
    assert!(!floor.admits(request_id(4)));
    assert!(floor.admits(request_id(5)));
}

#[test]
fn a_floor_rises_to_the_highest_request_and_never_goes_down() {
    let raised = RequestFloor::default().raised([request_id(2), request_id(7), request_id(5)]);
    assert_eq!(raised.request, Some(request_id(7)));
    assert_eq!(raised.raised([request_id(3)]).request, Some(request_id(7)));
    assert_eq!(RequestFloor::default().raised([]).request, None);
}

#[test]
fn a_floor_record_reads_back_as_written() {
    let floor = RequestFloor {
        request: Some(request_id(9)),
    };
    let text = serde_json::to_string(&floor).unwrap();
    assert_eq!(text, r#"{"request":9}"#);
    assert_eq!(serde_json::from_str::<RequestFloor>(&text).unwrap(), floor);
}
