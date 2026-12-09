//! Profile rendering and refresh contracts with an injected clock and history facts.
use super::*;
use agent_core::{
    decide::ladder::Trouble,
    history::EndKind,
    kinds::{CliKind, Role},
    model_profile::{HandoverFact, HandoverReason, RunFact, RunSpan},
    state::RoundEnd,
};

fn at(value: &str) -> Timestamp {
    value.parse().unwrap()
}
fn now() -> Timestamp {
    at("2026-12-09T12:00:00Z")
}
fn run(agent: &str, tokens: Option<u64>) -> Fact {
    Fact::Run(RunFactRow {
        run: "run-20261209-000000-aaaa".parse().unwrap(),
        at: now(),
        cli: CliKind::Codex,
        fact: RunFact {
            agent: agent.parse().unwrap(),
            role: Role::Member,
            how: EndKind::Reported,
            tokens_written: tokens,
            last_context: tokens,
            tool_calls: 2,
            failed_calls: 0,
            calls_with_outcome: 0,
            commit_cuts: 0,
        },
    })
}
fn round(index: u8) -> Fact {
    let opened = at("2026-12-09T00:00:00Z");
    Fact::Round(RoundFacts {
        round: format!("round-20261209-000000-aaa{index}").parse().unwrap(),
        owner: "model-a".parse().unwrap(),
        role: Role::Member,
        cli: CliKind::Codex,
        end: RoundEnd::Merged,
        opened,
        closed: now(),
        draft_at: Some(at("2026-12-09T00:40:00Z")),
        ready_at: Some(at("2026-12-09T01:00:00Z")),
        review_asked_at: Some(at("2026-12-09T01:00:00Z")),
        approved_at: Some(at("2026-12-09T02:30:00Z")),
        fix_passes: 1,
        handovers: if index == 3 {
            vec![HandoverFact {
                reason: HandoverReason::Known(Trouble::NoStatus),
                owner_done_before: false,
            }]
        } else {
            vec![]
        },
        owner_runs: vec![RunSpan {
            started: opened,
            ended: Some(at("2026-12-09T00:20:00Z")),
        }],
        gates_failed_before_pass: 1,
        checks_with_issues: 2,
        questions: 3,
        controls: 4,
        cost_usd: Some(1.25),
    })
}
fn facts() -> Vec<Fact> {
    (0..4)
        .map(round)
        .chain([
            run("model-b", None),
            run("model-a", Some(100)),
            run("model-a", Some(300)),
            run("model-a", None),
        ])
        .collect()
}
fn snapshot(facts: Vec<Fact>) -> Arc<Days> {
    Cache::default()
        .refresh_with(now(), Zone::Utc, |_, _| Ok(facts))
        .unwrap()
}
fn output(days: &Days, query: &str) -> Markup {
    render(days, now(), Zone::Utc, &Filters::parse(query).unwrap()).unwrap()
}
#[test]
fn renders_ranked_tables_with_delivery_times_usage_coverage_and_unknown_outcomes() {
    let html = output(&snapshot(facts()), "days=all");
    assert_eq!(html.matches("<table class=\"profile-table\">").count(), 4);
    for table in html.split("<tbody>").skip(1) {
        assert!(table.find("model-a").unwrap() < table.find("model-b").unwrap());
    }
    assert!(html.contains("style=\"width: 75%\""));
    assert!(html.contains("<span class=\"profile-value\">75</span>"));
    assert_eq!(html.matches("class=\"profile-bar\"").count(), 1);
    assert!(html.contains("<td>40</td><td>60</td><td>90</td><td>720</td><td>20</td><td>1</td>"));
    assert!(html.contains("200 / 100 <small class=\"profile-cover\">2/3</small>"));
    assert!(html.contains("<td>1.25</td><td>2.0</td><td>— <small class=\"profile-cover\">0/3</small></td>"));
    assert!(html.contains("#501"));
    assert!(html.contains("provider"));
}
#[test]
fn filters_run_and_round_start_days_roles_and_historical_clis() {
    let mut old = round(0);
    if let Fact::Round(ref mut r) = old {
        r.owner = "old-model".parse().unwrap();
        r.opened = at("2026-11-29T00:00:00Z");
    }
    let mut old_run = run("old-model", Some(900));
    if let Fact::Run(ref mut r) = old_run {
        r.at = at("2026-11-29T00:00:00Z");
        r.cli = CliKind::Claude;
    }
    let days = snapshot(facts().into_iter().chain([old, old_run]).collect());
    assert!(output(&days, "days=all").contains("old-model"));
    assert!(!output(&days, "days=7").contains("old-model"));
    assert!(output(&days, "days=all&role=coordinator").contains("No runs in this range."));
    let claude = output(&days, "days=all&cli=claude");
    assert!(claude.contains("old-model"));
    assert!(!claude.contains("model-a"));
    // The old round belongs to Codex; filtering its run's CLI does not reattribute ownership.
    assert!(!claude.contains("class=\"profile-bar\""));
}
#[test]
fn rereads_past_days_after_sixty_seconds_and_keeps_snapshot_when_loading_fails() {
    let mut cache = Cache::default();
    let mut past = run("late-model", Some(100));
    if let Fact::Run(ref mut r) = past {
        r.at = at("2026-12-02T23:59:00Z");
    }
    let first = cache.refresh_with(now(), Zone::Utc, |_, _| Ok(vec![])).unwrap();
    let same = cache
        .refresh_with(at("2026-12-09T12:00:59Z"), Zone::Utc, |_, _| panic!("cached"))
        .unwrap();
    assert!(Arc::ptr_eq(&first, &same));
    let later = cache
        .refresh_with(at("2026-12-09T12:01:00Z"), Zone::Utc, |from, _| {
            assert!(from < at("2026-12-02T00:00:00Z"));
            Ok(vec![past, round(0)])
        })
        .unwrap();
    assert!(output(&later, "days=all").contains("late-model"));
    let failure = cache.refresh_with(at("2026-12-09T12:02:00Z"), Zone::Utc, |_, _| {
        Err(ReadError::Value {
            table: "runs",
            key: "broken".into(),
            column: "cli",
            source: agent_runtime::history::ValueProblem::Rule { rule: "invalid" },
        })
    });
    assert!(matches!(failure, Err(Error::History(_))));
    let kept = cache
        .refresh_with(at("2026-12-09T12:01:30Z"), Zone::Utc, |_, _| {
            panic!("previous timestamp retained")
        })
        .unwrap();
    assert!(Arc::ptr_eq(&later, &kept));
}

#[test]
fn explains_that_done_exempts_only_round_overdue_handovers() {
    let html = output(&snapshot(facts()), "days=all");
    assert!(html.contains("A round-overdue handover after the member reported DONE (#501)"));
}
