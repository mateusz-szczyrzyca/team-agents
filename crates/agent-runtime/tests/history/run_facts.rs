//! Ended-run facts selected and attributed through the read-only public API.

use agent_core::cli::ActivityEvent;
use agent_core::history::{EndKind, Record, Step};
use agent_core::kinds::Role;
use agent_core::model_profile::RunFact;
use agent_runtime::history::{ReadError, Reader, Store};

use super::run_facts_fixture::{FROM, MEMBER, TO, run_facts_history, stamp, write_cut};

/// Expected first run, including outcomes recorded separately from calls.
fn first() -> RunFact {
    RunFact {
        agent: "codex-1".parse().unwrap(),
        role: Role::Member,
        how: EndKind::Reported,
        tokens_written: Some(100),
        last_context: Some(1_000),
        tool_calls: 3,
        failed_calls: 1,
        calls_with_outcome: 3,
        commit_cuts: 0,
    }
}

/// Reads the fixture's selected days.
fn facts(path: &std::path::Path) -> Vec<RunFact> {
    Reader::open(path)
        .unwrap()
        .run_facts_between(stamp(FROM), stamp(TO))
        .unwrap()
}

#[test]
fn run_facts_include_only_ended_runs_in_start_order_with_usage_calls_and_cuts() {
    let (_dir, path, _db) = run_facts_history();
    let second = RunFact {
        how: EndKind::NoStatus,
        tokens_written: Some(300),
        last_context: None,
        tool_calls: 0,
        failed_calls: 0,
        calls_with_outcome: 0,
        ..first()
    };
    let third = RunFact {
        how: EndKind::RateLimited,
        tokens_written: None,
        commit_cuts: 1,
        ..second.clone()
    };
    let fourth = RunFact {
        agent: "claude-1".parse().unwrap(),
        role: Role::Reviewer,
        how: EndKind::Reported,
        tokens_written: Some(400),
        last_context: Some(2_000),
        ..second.clone()
    };
    assert_eq!(facts(&path), vec![first(), second, third, fourth]);
}

#[test]
fn run_facts_start_bounds_are_inclusive_then_exclusive_and_end_may_follow_window() {
    let (_dir, path, _db) = run_facts_history();
    let reader = Reader::open(&path).unwrap();
    assert_eq!(
        reader
            .run_facts_between(stamp("2026-12-02T10:00:00Z"), stamp("2026-12-02T10:00:01Z"))
            .unwrap(),
        vec![first()]
    );
    for (from, to) in [(FROM, FROM), (TO, FROM), ("2026-12-02T14:00:00Z", TO)] {
        assert_eq!(reader.run_facts_between(stamp(from), stamp(to)).unwrap(), vec![]);
    }
}

#[test]
fn run_facts_cuts_match_task_and_inclusive_run_span_even_after_selection_window() {
    let (_dir, path, mut db) = run_facts_history();
    for (task, at) in [
        (MEMBER, "2026-12-02T09:59:59Z"),
        (MEMBER, "2026-12-02T10:00:00Z"),
        (MEMBER, "2026-12-02T10:10:00Z"),
        (MEMBER, "2026-12-02T10:10:01Z"),
        ("task-20261202-090000-zzzz", "2026-12-02T10:05:00Z"),
    ] {
        write_cut(&mut db, task, at);
    }
    let mut expected = first();
    expected.commit_cuts = 2;
    assert_eq!(
        Reader::open(&path)
            .unwrap()
            .run_facts_between(stamp("2026-12-02T10:00:00Z"), stamp("2026-12-02T10:00:01Z"))
            .unwrap(),
        vec![expected]
    );
}

#[test]
fn run_facts_count_all_four_call_kinds_but_not_message_or_result_steps() {
    let (_dir, path, mut db) = run_facts_history();
    let events = [
        ActivityEvent::FileEdit {
            path: "é.rs".to_owned(),
        },
        ActivityEvent::BusCall {
            tool: "read_messages".to_owned(),
            arguments: "messages".to_owned(),
        },
        ActivityEvent::ToolCall {
            name: "read".to_owned(),
            summary: "source".to_owned(),
        },
        ActivityEvent::Info("metadata".to_owned()),
        ActivityEvent::Error("diagnostic".to_owned()),
    ];
    let records = events
        .into_iter()
        .zip(8_u32..)
        .map(|(event, number)| {
            Record::Step(Box::new(Step {
                run: "run-20261202-100000-r1r1".parse().unwrap(),
                number: number.try_into().unwrap(),
                at: stamp("2026-12-02T10:02:00Z"),
                event,
            }))
        })
        .collect::<Vec<_>>();
    db.write(&records).unwrap();
    let mut expected = first();
    expected.tool_calls = 6;
    assert_eq!(facts(&path).first(), Some(&expected));
}

#[test]
fn run_facts_reject_invalid_selected_agent_role_end_and_token_count() {
    for (sql, table) in [
        ("UPDATE runs SET agent = 'bad name' WHERE run LIKE '%r1r1'", "runs"),
        ("UPDATE runs SET role = 'unknown' WHERE run LIKE '%r1r1'", "runs"),
        ("UPDATE run_ends SET how = 'unknown' WHERE run LIKE '%r1r1'", "run_ends"),
        ("UPDATE run_ends SET at = 'invalid' WHERE run LIKE '%r1r1'", "run_ends"),
        (
            "UPDATE run_ends SET at = '2026-12-02T09:00:00Z' WHERE run LIKE '%r1r1'",
            "run_ends",
        ),
        (
            "UPDATE steps SET kind = 'unknown' WHERE run LIKE '%r1r1' AND n = 1",
            "steps",
        ),
        (
            "UPDATE steps SET outcome = 'unknown' WHERE run LIKE '%r1r1' AND n = 3",
            "steps",
        ),
        (
            "UPDATE run_usage SET tokens_written = -1 WHERE run LIKE '%r1r1'",
            "run_usage",
        ),
    ] {
        let (_dir, path, _db) = run_facts_history();
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute_batch("PRAGMA ignore_check_constraints = ON;").unwrap();
        raw.execute(sql, []).unwrap();
        let error = Reader::open(&path)
            .unwrap()
            .run_facts_between(stamp(FROM), stamp(TO))
            .unwrap_err();
        assert!(matches!(error, ReadError::Value { table: found, .. } if found == table));
    }
}

#[test]
fn run_facts_legacy_usage_and_outcomes_stay_unknown_without_migrating() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("../fixtures/history-before-run-usage-v21.sql"))
        .unwrap();
    raw.execute_batch(
        "INSERT INTO runs (run, team, task, at, agent, tier, cli, role, why, prompt, worktree, branch, cut) \
         VALUES ('run-20261202-100000-r1r1', 'team-20261202-090000-tttt', 'task-20261202-090000-mmmm', \
         '2026-12-02T10:00:00Z', 'codex-1', 'normal', 'codex', 'member', 'first_run', 'p', '/w', 'b', ''); \
         INSERT INTO run_ends (run, at, how, outcome, cut) \
         VALUES ('run-20261202-100000-r1r1', '2026-12-02T10:10:00Z', 'reported', 'DONE', ''); \
         INSERT INTO steps (run, n, at, kind, text, cut) \
         VALUES ('run-20261202-100000-r1r1', 1, '2026-12-02T10:01:00Z', 'command', 'cargo check', '');",
    )
    .unwrap();
    let expected = RunFact {
        tokens_written: None,
        last_context: None,
        tool_calls: 1,
        calls_with_outcome: 0,
        failed_calls: 0,
        ..first()
    };
    assert_eq!(facts(&path), vec![expected]);
    assert_eq!(
        raw.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        21
    );
}

#[test]
fn run_facts_report_database_query_errors() {
    let (_dir, path, _db) = run_facts_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute("DROP TABLE steps", []).unwrap();
    let error = Reader::open(&path)
        .unwrap()
        .run_facts_between(stamp(FROM), stamp(TO))
        .unwrap_err();
    assert!(matches!(error, ReadError::Query { .. }));
}

#[test]
fn run_facts_order_by_time_and_normalize_legacy_fractional_precision() {
    let (_dir, path, _db) = run_facts_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch(
        "UPDATE runs SET at = '2026-12-02T10:00:00.1Z' WHERE run LIKE '%r1r1';
         UPDATE runs SET at = '2026-12-02T09:59:59Z' WHERE run LIKE '%r2r2';",
    )
    .unwrap();
    assert_eq!(
        facts(&path).iter().map(|fact| fact.tokens_written).collect::<Vec<_>>(),
        vec![Some(300), Some(100), None, Some(400)]
    );
    assert_eq!(
        Reader::open(&path)
            .unwrap()
            .run_facts_between(
                stamp("2026-12-02T10:00:00.100000000Z"),
                stamp("2026-12-02T10:00:00.100000001Z")
            )
            .unwrap(),
        vec![first()]
    );
}

#[test]
fn run_facts_exclude_an_ended_run_starting_exactly_at_to() {
    let (_dir, path, _db) = run_facts_history();
    let reader = Reader::open(&path).unwrap();

    let selected = reader
        .run_facts_between(stamp("2026-12-02T10:00:00Z"), stamp("2026-12-02T11:00:00Z"))
        .unwrap();

    assert_eq!(selected, vec![first()]);
}

#[test]
fn run_facts_before_daemon_logs_have_zero_cuts_without_migrating() {
    use agent_runtime::history::HistoryDb;
    use agent_runtime::history::schema::MIGRATIONS;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open_with(&path, &MIGRATIONS[..3], super::support::roomy()).unwrap();
    drop(db);
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch(
        "INSERT INTO runs (run, team, task, at, agent, tier, cli, role, why, prompt, worktree, branch, cut) \
         VALUES ('run-20261202-100000-r1r1', 'team-20261202-090000-tttt', 'task-20261202-090000-mmmm', \
         '2026-12-02T10:00:00Z', 'codex-1', 'normal', 'codex', 'member', 'first_run', 'p', '/w', 'b', ''); \
         INSERT INTO run_ends (run, at, how, outcome, cut) \
         VALUES ('run-20261202-100000-r1r1', '2026-12-02T10:10:00Z', 'reported', 'DONE', '');",
    )
    .unwrap();
    drop(raw);
    let before = std::fs::read(&path).unwrap();
    let expected = RunFact {
        tokens_written: None,
        last_context: None,
        tool_calls: 0,
        calls_with_outcome: 0,
        failed_calls: 0,
        commit_cuts: 0,
        ..first()
    };

    assert_eq!(facts(&path), vec![expected]);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let raw = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(
        raw.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        3
    );
    assert_eq!(
        raw.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name = 'daemon_logs'",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
}
