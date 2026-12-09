//! Specifications for the model profile's pure history calculations.

use super::*;

fn at(minutes: i64) -> Timestamp {
    let start: Timestamp = "2026-12-01T00:00:00Z".parse().unwrap();
    Timestamp::from_utc(start.as_utc() + time::Duration::minutes(minutes)).unwrap()
}

fn round(agent: &str) -> RoundFacts {
    RoundFacts {
        round: "round-20261201-000000-abcd".parse().unwrap(),
        owner: agent.parse().unwrap(),
        role: Role::Member,
        cli: CliKind::Codex,
        end: RoundEnd::Merged,
        opened: at(0),
        closed: at(200),
        draft_at: Some(at(20)),
        ready_at: Some(at(25)),
        review_asked_at: Some(at(30)),
        approved_at: Some(at(60)),
        fix_passes: 0,
        handovers: vec![],
        owner_runs: vec![RunSpan {
            started: at(0),
            ended: Some(at(10)),
        }],
        gates_failed_before_pass: 0,
        checks_with_issues: 0,
        questions: 0,
        controls: 0,
        cost_usd: Some(2.0),
    }
}

fn run(agent: &str) -> RunFact {
    RunFact {
        agent: agent.parse().unwrap(),
        role: Role::Member,
        how: EndKind::Reported,
        tokens_written: None,
        last_context: None,
        tool_calls: 0,
        failed_calls: 0,
        calls_with_outcome: 0,
        commit_cuts: 0,
    }
}

fn handover(reason: HandoverReason, owner_done_before: bool) -> HandoverFact {
    HandoverFact {
        reason,
        owner_done_before,
    }
}

#[test]
fn parses_every_trouble_word_and_preserves_absent_or_unknown_reasons() {
    for (trouble, word) in [
        (Trouble::NoStatus, "no_status"),
        (Trouble::Hang, "hang"),
        (Trouble::TurnLimit, "turn_limit"),
        (Trouble::NoToolCall, "no_tool_call"),
        (Trouble::Busy, "busy"),
        (Trouble::DaemonDown, "daemon_down"),
        (Trouble::ContextBound, "context_bound"),
        (Trouble::Failed, "failed"),
        (Trouble::RoundOverdue, "round_overdue"),
        (Trouble::Human, "human"),
        (Trouble::Swap, "swap"),
        (Trouble::Shift, "shift"),
        (Trouble::AccountChanged, "account_changed"),
    ] {
        assert_eq!(HandoverReason::parse(Some(word)), HandoverReason::Known(trouble));
    }
    assert_eq!(HandoverReason::parse(None), HandoverReason::Replacement);
    for word in ["later", "później", "", "NoStatus"] {
        assert_eq!(
            HandoverReason::parse(Some(word)),
            HandoverReason::Unrecognised(word.to_owned())
        );
    }
}

#[test]
fn blame_distinguishes_model_failures_from_external_causes_and_completed_work() {
    for trouble in [
        Trouble::NoStatus,
        Trouble::Hang,
        Trouble::TurnLimit,
        Trouble::NoToolCall,
        Trouble::Failed,
    ] {
        assert_eq!(
            blame(&handover(HandoverReason::Known(trouble), false)),
            HandoverBlame::ItsFault
        );
        assert_eq!(
            blame(&handover(HandoverReason::Known(trouble), true)),
            HandoverBlame::ItsFault
        );
    }
    assert_eq!(
        blame(&handover(HandoverReason::Known(Trouble::RoundOverdue), false)),
        HandoverBlame::ItsFault
    );
    assert_eq!(
        blame(&handover(HandoverReason::Known(Trouble::RoundOverdue), true)),
        HandoverBlame::NotItsFault
    );
    for reason in [
        HandoverReason::Known(Trouble::Shift),
        HandoverReason::Known(Trouble::Swap),
        HandoverReason::Known(Trouble::Busy),
        HandoverReason::Known(Trouble::DaemonDown),
        HandoverReason::Known(Trouble::ContextBound),
        HandoverReason::Known(Trouble::Human),
        HandoverReason::Known(Trouble::AccountChanged),
        HandoverReason::Replacement,
        HandoverReason::Unrecognised("later".to_owned()),
    ] {
        assert_eq!(blame(&handover(reason, false)), HandoverBlame::NotItsFault);
    }
}

#[test]
fn outcome_prioritises_fault_then_external_handover_then_round_end() {
    let mut facts = round("model-a");
    assert_eq!(outcome(&facts), RoundOutcome::DeliveredAlone);
    facts.end = RoundEnd::Approved;
    assert_eq!(outcome(&facts), RoundOutcome::DeliveredAlone);
    facts.end = RoundEnd::Abandoned;
    assert_eq!(outcome(&facts), RoundOutcome::Abandoned);
    for end in [RoundEnd::Merged, RoundEnd::Approved, RoundEnd::Abandoned] {
        facts.end = end;
        facts.handovers = vec![handover(HandoverReason::Known(Trouble::Shift), false)];
        assert_eq!(outcome(&facts), RoundOutcome::TakenNotItsFault);
        facts
            .handovers
            .push(handover(HandoverReason::Known(Trouble::NoStatus), false));
        assert_eq!(outcome(&facts), RoundOutcome::TakenItsFault);
    }
}

#[test]
fn median_is_absent_for_empty_and_uses_lower_middle_for_even_counts() {
    for (mut values, expected) in [
        (vec![5], Some(5)),
        (vec![1, 9, 3], Some(3)),
        (vec![1, 2, 3, 4], Some(2)),
        (vec![], None),
        (vec![u64::MAX, 0], Some(0)),
    ] {
        assert_eq!(median(&mut values), expected);
    }
}

#[test]
fn profiles_score_delivery_and_median_item_times_instead_of_short_wakeup_times() {
    let mut rounds = vec![];
    for (draft, review, fixes) in [(20, 30, 0), (40, 90, 2), (60, 120, 0)] {
        let mut facts = round("model-a");
        facts.draft_at = Some(at(draft));
        facts.approved_at = Some(at(30 + review));
        facts.fix_passes = fixes;
        rounds.push(facts);
    }
    let mut taken = round("model-a");
    taken
        .handovers
        .push(handover(HandoverReason::Known(Trouble::NoStatus), false));
    rounds.push(taken);
    let mut swapped = round("model-b");
    swapped
        .handovers
        .push(handover(HandoverReason::Known(Trouble::Swap), false));
    rounds.push(swapped);
    let mut abandoned = round("model-b");
    abandoned.end = RoundEnd::Abandoned;
    rounds.push(abandoned);
    let rows = profile_rows(&rounds, &[run("model-b"), run("model-a")]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].agent, "model-a".parse().unwrap());
    assert_eq!(
        rows[0].delivery,
        Some(Delivery {
            delivered_alone: 3,
            taken_its_fault: 1,
            taken_not_its_fault: 0,
            abandoned: 0,
            score: Some(75),
            first_review_approved: 2,
            fix_passes: Some(2.0 / 3.0),
        })
    );
    assert_eq!(
        rows[0].times,
        ItemTimes {
            to_draft: Some(40),
            to_ready: Some(25),
            review_to_approval: Some(90),
            to_merge: Some(200),
            work: Some(10),
            runs_per_item: Some(1),
        }
    );
    assert_eq!(
        rows[1].delivery,
        Some(Delivery {
            taken_not_its_fault: 1,
            abandoned: 1,
            ..Delivery::default()
        })
    );
    assert_eq!(rows[1].times, ItemTimes::default());
}

#[test]
fn run_usage_reports_partial_coverage_and_keeps_provider_failures_out_of_score() {
    let mut runs = vec![run("model-a"), run("model-a"), run("model-a")];
    runs[0].tokens_written = Some(100);
    runs[1].tokens_written = Some(300);
    runs[0].last_context = Some(0);
    runs[1].last_context = Some(400);
    runs[0].how = EndKind::NoStatus;
    runs[1].how = EndKind::RateLimited;
    let rows = profile_rows(&[round("model-a")], &runs);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        row.usage.tokens_written,
        ReportedUsage {
            average: Some(200.0),
            median: Some(100),
            reported: 2
        }
    );
    assert_eq!(
        row.usage.last_context,
        ReportedUsage {
            average: Some(200.0),
            median: Some(0),
            reported: 2
        }
    );
    assert_eq!(row.usage.runs, 3);
    assert_eq!(row.own.no_status, 1);
    assert_eq!(row.provider.rate_limited, 1);
    assert_eq!(row.delivery.as_ref().unwrap().score, Some(100));
}

#[test]
fn failed_calls_use_only_explicit_outcomes_and_missing_outcomes_remain_absent() {
    let mut measured = run("measured");
    measured.tool_calls = 10;
    measured.calls_with_outcome = 4;
    measured.failed_calls = 1;
    let mut unknown = run("unknown");
    unknown.tool_calls = 10;
    let rows = profile_rows(&[], &[measured, unknown]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].usage.tool_calls_per_run, Some(10.0));
    assert_eq!(rows[0].usage.failed_tool_calls, Some(25));
    assert_eq!(rows[1].usage.tool_calls_per_run, Some(10.0));
    assert_eq!(rows[1].usage.failed_tool_calls, None);
}

#[test]
fn cost_is_missing_if_any_delivered_round_has_unknown_owner_run_cost() {
    let mut missing = round("model-a");
    missing.cost_usd = None;
    let rows = profile_rows(&[round("model-a"), missing], &[run("model-a")]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].usage.cost_per_delivered_item, None);
    let mut external = round("model-a");
    external.handovers.push(handover(HandoverReason::Replacement, false));
    external.cost_usd = None;
    let rows = profile_rows(&[round("model-a"), round("model-a"), external], &[run("model-a")]);
    assert_eq!(rows[0].usage.cost_per_delivered_item, Some(2.0));
}

#[test]
fn reviewer_runs_get_rows_without_delivery_times_or_usage_invented_from_missing_data() {
    let mut reviewer = run("reviewer");
    reviewer.role = Role::Reviewer;
    let mut other_role = round("reviewer");
    other_role.owner = reviewer.agent.clone();
    let rows = profile_rows(&[other_role], &[reviewer]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, Role::Reviewer);
    assert_eq!(rows[0].delivery, None);
    assert_eq!(rows[0].times, ItemTimes::default());
    assert_eq!(rows[0].usage.tokens_written, ReportedUsage::default());
    assert_eq!(rows[0].usage.last_context, ReportedUsage::default());
    assert_eq!(rows[0].usage.cost_per_delivered_item, None);
    assert_eq!(rows[0].own.failed_gates, None);
    assert_eq!(profile_rows(&[round("absent")], &[]), vec![]);
}

#[test]
fn problems_average_only_delivered_and_at_fault_rounds_and_count_each_fault_handover() {
    let mut delivered = round("model-a");
    delivered.gates_failed_before_pass = 2;
    delivered.checks_with_issues = 4;
    delivered.questions = 6;
    delivered.controls = 8;
    let mut taken = delivered.clone();
    taken.handovers = vec![
        handover(HandoverReason::Known(Trouble::NoStatus), false),
        handover(HandoverReason::Known(Trouble::Hang), false),
    ];
    taken.gates_failed_before_pass = 0;
    taken.checks_with_issues = 0;
    taken.questions = 0;
    taken.controls = 0;
    let mut excluded = delivered.clone();
    excluded.handovers = vec![handover(HandoverReason::Replacement, false)];
    let mut abandoned = delivered.clone();
    abandoned.end = RoundEnd::Abandoned;
    let mut runs: Vec<_> = [
        EndKind::TurnLimit,
        EndKind::Hung,
        EndKind::QuotaExhausted,
        EndKind::Stopped,
    ]
    .into_iter()
    .map(|how| RunFact { how, ..run("model-a") })
    .collect();
    runs[0].commit_cuts = 2;
    runs[1].commit_cuts = 1;
    let rows = profile_rows(&[delivered, taken, excluded, abandoned], &runs);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].own,
        OwnProblems {
            no_status: 0,
            turn_limit: 1,
            hung: 1,
            handovers: 2,
            commit_cuts: 3,
            failed_gates: Some(1.0),
            checks_with_issues: Some(2.0),
            questions: Some(3.0),
            controls: Some(4.0),
        }
    );
    assert_eq!(
        rows[0].provider,
        ProviderProblems {
            rate_limited: 0,
            quota_exhausted: 1
        }
    );
}

#[test]
fn item_times_ignore_missing_endpoints_and_sum_run_seconds_before_truncating_minutes() {
    let mut facts = round("model-a");
    facts.end = RoundEnd::Approved;
    facts.draft_at = None;
    facts.ready_at = None;
    facts.approved_at = None;
    let halfway = Timestamp::from_utc(at(0).as_utc() + time::Duration::seconds(30)).unwrap();
    facts.owner_runs = vec![
        RunSpan {
            started: at(0),
            ended: Some(halfway),
        },
        RunSpan {
            started: at(0),
            ended: Some(halfway),
        },
        RunSpan {
            started: at(0),
            ended: None,
        },
    ];
    let rows = profile_rows(&[facts], &[run("model-a")]);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].times,
        ItemTimes {
            work: Some(1),
            runs_per_item: Some(3),
            ..ItemTimes::default()
        }
    );
}

#[test]
fn ordering_uses_score_then_delivery_count_then_name_and_keeps_roles_distinct() {
    let mut rounds = vec![round("z"), round("z"), round("a"), round("best")];
    let mut taken = round("z");
    taken.handovers = vec![handover(HandoverReason::Known(Trouble::Failed), false)];
    rounds.push(taken);
    let mut taken = round("a");
    taken.handovers = vec![handover(HandoverReason::Known(Trouble::Failed), false)];
    rounds.extend([taken.clone(), round("a"), taken]);
    let mut reviewer = run("a");
    reviewer.role = Role::Reviewer;
    let rows = profile_rows(&rounds, &[run("z"), run("a"), run("best"), reviewer, run("none")]);
    assert_eq!(
        rows.iter().map(|r| (r.agent.to_string(), r.role)).collect::<Vec<_>>(),
        vec![
            ("best".to_owned(), Role::Member),
            ("z".to_owned(), Role::Member),
            ("a".to_owned(), Role::Member),
            ("a".to_owned(), Role::Reviewer),
            ("none".to_owned(), Role::Member),
        ]
    );
    assert_eq!(rows[1].delivery.as_ref().unwrap().score, Some(66));
    assert_eq!(rows[2].delivery.as_ref().unwrap().score, Some(50));
}

#[test]
fn ordering_breaks_equal_scores_by_delivered_count_then_name() {
    let rows = profile_rows(
        &[round("z"), round("z"), round("b"), round("a")],
        &[run("b"), run("a"), run("z")],
    );
    assert_eq!(
        rows.iter().map(|r| r.agent.to_string()).collect::<Vec<_>>(),
        vec!["z", "a", "b"]
    );
}

#[test]
fn usage_handles_maximum_tokens_without_integer_sum_overflow() {
    let mut fact = run("model-a");
    fact.tokens_written = Some(u64::MAX);
    fact.last_context = Some(u64::MAX);
    let rows = profile_rows(&[], &[fact.clone(), fact]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].usage.tokens_written.median, Some(u64::MAX));
    assert_eq!(rows[0].usage.tokens_written.average, Some(18_446_744_073_709_551_616.0));
    assert_eq!(rows[0].usage.tokens_written.reported, 2);
}

#[test]
fn item_times_clamp_reversed_and_equal_intervals_to_zero() {
    for end in [at(-1), at(0)] {
        let mut facts = round("model-a");
        facts.closed = end;
        facts.draft_at = Some(end);
        facts.ready_at = Some(end);
        facts.review_asked_at = Some(at(0));
        facts.approved_at = Some(end);
        facts.owner_runs = vec![RunSpan {
            started: at(0),
            ended: Some(end),
        }];

        let rows = profile_rows(&[facts], &[run("model-a")]);

        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].times,
            ItemTimes {
                to_draft: Some(0),
                to_ready: Some(0),
                review_to_approval: Some(0),
                to_merge: Some(0),
                work: Some(0),
                runs_per_item: Some(1),
            }
        );
    }
}
