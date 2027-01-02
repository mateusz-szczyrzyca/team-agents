//! Public reader assertions for owner-attributed round facts.

use agent_core::decide::ladder::Trouble;
use agent_core::kinds::{CliKind, Role};
use agent_core::model_profile::{HandoverFact, HandoverReason, RoundFacts, RunSpan};
use agent_core::state::RoundEnd;
use agent_runtime::history::{ReadError, Reader};

use super::profile_fixture::{FROM, TO, profile_history, stamp};

/// Reads all fixture rounds.
fn facts(path: &std::path::Path) -> Vec<RoundFacts> {
    Reader::open(path)
        .unwrap()
        .round_facts_between(stamp(FROM), stamp(TO))
        .unwrap()
}

/// Expected facts of the member-owned merged round.
fn round_a() -> RoundFacts {
    RoundFacts {
        round: "round-20261202-100000-aaaa".parse().unwrap(),
        owner: "codex-1".parse().unwrap(),
        role: Role::Member,
        cli: CliKind::Codex,
        end: RoundEnd::Merged,
        opened: stamp("2026-12-02T10:00:00Z"),
        closed: stamp("2026-12-02T13:00:00Z"),
        draft_at: Some(stamp("2026-12-02T10:20:00Z")),
        ready_at: Some(stamp("2026-12-02T10:50:00Z")),
        review_asked_at: Some(stamp("2026-12-02T10:51:00Z")),
        approved_at: Some(stamp("2026-12-02T12:30:00Z")),
        fix_passes: 2,
        handovers: vec![],
        owner_runs: vec![RunSpan {
            started: stamp("2026-12-02T10:01:00Z"),
            ended: Some(stamp("2026-12-02T10:50:00Z")),
        }],
        gates_failed_before_pass: 1,
        checks_with_issues: 1,
        questions: 1,
        controls: 1,
        cost_usd: None,
    }
}

#[test]
fn closed_rounds_have_owner_times_problems_and_matching_handovers() {
    let (_dir, path, _db) = profile_history();
    let mut b = round_a();
    b.round = "round-20261202-140000-bbbb".parse().unwrap();
    b.owner = "claude-1".parse().unwrap();
    b.role = Role::Coordinator;
    b.cli = CliKind::Claude;
    b.opened = stamp("2026-12-02T14:00:00Z");
    b.closed = stamp("2026-12-02T15:00:00Z");
    b.draft_at = Some(stamp("2026-12-02T14:10:00Z"));
    b.ready_at = None;
    b.review_asked_at = None;
    b.approved_at = None;
    b.fix_passes = 0;
    b.gates_failed_before_pass = 0;
    b.checks_with_issues = 0;
    b.questions = 0;
    b.controls = 0;
    b.owner_runs = vec![RunSpan {
        started: stamp("2026-12-02T14:00:30Z"),
        ended: Some(stamp("2026-12-02T14:40:00Z")),
    }];
    let mut e = b.clone();
    e.round = "round-20261203-090000-eeee".parse().unwrap();
    e.owner = "codex-1".parse().unwrap();
    e.role = Role::Member;
    e.cli = CliKind::Codex;
    e.opened = stamp("2026-12-03T09:00:00Z");
    e.closed = stamp("2026-12-03T11:00:00Z");
    e.draft_at = None;
    e.owner_runs = vec![RunSpan {
        started: stamp("2026-12-03T09:01:00Z"),
        ended: Some(stamp("2026-12-03T09:30:00Z")),
    }];
    e.handovers = vec![HandoverFact {
        reason: HandoverReason::Known(Trouble::RoundOverdue),
        owner_done_before: true,
    }];
    let mut f = e.clone();
    f.round = "round-20261203-120000-ffff".parse().unwrap();
    f.end = RoundEnd::Abandoned;
    f.opened = stamp("2026-12-03T12:00:00Z");
    f.closed = stamp("2026-12-03T13:00:00Z");
    f.owner_runs = vec![RunSpan {
        started: stamp("2026-12-03T12:01:00Z"),
        ended: Some(stamp("2026-12-03T12:20:00Z")),
    }];
    f.handovers = vec![
        HandoverFact {
            reason: HandoverReason::Known(Trouble::RoundOverdue),
            owner_done_before: false,
        },
        HandoverFact {
            reason: HandoverReason::Replacement,
            owner_done_before: false,
        },
    ];
    assert_eq!(facts(&path), vec![round_a(), b, e, f]);
}

#[test]
fn opening_bounds_are_inclusive_then_exclusive() {
    let (_dir, path, _db) = profile_history();
    let reader = Reader::open(&path).unwrap();
    assert_eq!(
        reader
            .round_facts_between(stamp("2026-12-02T10:00:00Z"), stamp("2026-12-02T14:00:00Z"))
            .unwrap(),
        vec![round_a()]
    );
    assert_eq!(reader.round_facts_between(stamp(TO), stamp(FROM)).unwrap(), vec![]);
    assert_eq!(reader.round_facts_between(stamp(FROM), stamp(FROM)).unwrap(), vec![]);
}

#[test]
fn worker_and_solo_owners_precede_coordinators_and_reviewer_only_rounds_are_omitted() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    for role in ["worker", "solo"] {
        raw.execute(
            "UPDATE runs SET role = ?1 WHERE run = 'run-20261202-100100-aaaa'",
            [role],
        )
        .unwrap();
        let mut expected = round_a();
        expected.role = role.parse().unwrap();
        assert_eq!(facts(&path).first(), Some(&expected));
    }
    raw.execute(
        "UPDATE runs SET role = 'reviewer' WHERE run = 'run-20261202-140030-bbbb'",
        [],
    )
    .unwrap();
    assert_eq!(facts(&path).len(), 3);
}

#[test]
fn first_times_lowest_review_pass_and_first_passed_owner_gate_are_used() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch("
        INSERT INTO history_records (kind, at, team, payload, cut)
        SELECT kind, '2026-12-02T11:30:00Z', team, payload, cut FROM history_records WHERE kind = 'pull_opened' AND substr(at, 1, 19) = '2026-12-02T10:20:00';
        INSERT INTO history_record_rounds VALUES (last_insert_rowid(), 1, 'round-20261202-100000-aaaa');
        INSERT INTO history_records (kind, at, team, payload, cut)
        SELECT kind, '2026-12-02T11:20:00Z', team, json_set(payload, '$.pass', 0), cut FROM history_records WHERE kind = 'review_asked';
        INSERT INTO history_record_rounds VALUES (last_insert_rowid(), 1, 'round-20261202-100000-aaaa');
        INSERT INTO history_records (kind, at, team, payload, cut)
        SELECT kind, '2026-12-02T11:25:00Z', team, payload, cut FROM history_records WHERE kind = 'gate' AND json_extract(payload, '$.record.result.outcome.kind') = 'failed';
        INSERT INTO history_record_rounds VALUES (last_insert_rowid(), 1, 'round-20261202-100000-aaaa');
    ").unwrap();
    let mut expected = round_a();
    expected.review_asked_at = Some(stamp("2026-12-02T11:20:00Z"));
    assert_eq!(facts(&path).first(), Some(&expected));
}

#[test]
fn owner_runs_include_unfinished_spans_and_cost_requires_every_run() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute(
        "UPDATE run_rounds SET round = 'round-20261202-100000-aaaa' WHERE run = 'run-20261202-160100-cccc'",
        [],
    )
    .unwrap();
    raw.execute(
        "INSERT INTO run_usage (run, cost_usd) VALUES ('run-20261202-100100-aaaa', 0.5)",
        [],
    )
    .unwrap();
    let mut expected = round_a();
    expected.owner_runs.push(RunSpan {
        started: stamp("2026-12-02T16:01:00Z"),
        ended: None,
    });
    assert_eq!(facts(&path).first(), Some(&expected));
    raw.execute(
        "INSERT INTO run_usage (run, cost_usd) VALUES ('run-20261202-160100-cccc', 0.25)",
        [],
    )
    .unwrap();
    expected.cost_usd = Some(0.75);
    assert_eq!(facts(&path).first(), Some(&expected));
}

#[test]
fn malformed_payloads_and_fields_omit_only_their_fact() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute(
        "UPDATE history_records SET payload = '{}' WHERE kind IN ('pull_ready', 'checked')",
        [],
    )
    .unwrap();
    raw.execute("UPDATE daemon_logs SET fields = '{\"from\":17}'", [])
        .unwrap();
    let mut expected = round_a();
    expected.ready_at = None;
    expected.checks_with_issues = 0;
    assert_eq!(facts(&path).first(), Some(&expected));
    assert_eq!(facts(&path).last().map(|fact| &fact.handovers), Some(&vec![]));
}

#[test]
fn unknown_round_end_is_a_read_error() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute(
        "UPDATE history_records SET payload = json_set(payload, '$.end', 'future') WHERE kind = 'round_closed'",
        [],
    )
    .unwrap();
    let result = Reader::open(&path).unwrap().round_facts_between(stamp(FROM), stamp(TO));
    assert!(matches!(
        result,
        Err(ReadError::Value {
            table: "history_records",
            ..
        })
    ));
}

#[test]
fn done_must_precede_handover_and_unknown_reason_is_retained() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute(
        "UPDATE run_ends SET at = '2026-12-03T10:00:00Z' WHERE run = 'run-20261203-090100-eeee'",
        [],
    )
    .unwrap();
    raw.execute("UPDATE daemon_logs SET fields = json_set(fields, '$.reason', 'future_reason') WHERE substr(at, 1, 19) = '2026-12-03T10:00:00'", []).unwrap();
    assert_eq!(
        facts(&path).get(2).map(|fact| fact.handovers.clone()),
        Some(vec![HandoverFact {
            reason: HandoverReason::Unrecognised("future_reason".to_owned()),
            owner_done_before: false,
        }])
    );
}

#[test]
fn closure_without_event_tag_is_omitted() {
    let (_dir, path, _db) = profile_history();
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection.execute(
        "UPDATE history_records SET payload = json_remove(payload, '$.event') WHERE kind = 'round_closed' AND json_extract(payload, '$.round') = 'round-20261202-100000-aaaa'",
        [],
    ).unwrap();
    assert_eq!(
        facts(&path)
            .into_iter()
            .map(|fact| fact.round.to_string())
            .collect::<Vec<_>>(),
        vec![
            "round-20261202-140000-bbbb",
            "round-20261203-090000-eeee",
            "round-20261203-120000-ffff"
        ]
    );
}

#[test]
fn earliest_eligible_owner_wins_for_each_role_and_coordinator_fallback() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    for first in [Role::Member, Role::Worker, Role::Solo, Role::Coordinator] {
        let later_roles: &[Role] = if first == Role::Coordinator {
            &[Role::Coordinator]
        } else {
            &[Role::Member, Role::Worker, Role::Solo]
        };
        for later in later_roles {
            raw.execute(
                "UPDATE runs SET role = ?1 WHERE run = 'run-20261202-100030-aaaa'",
                [first.to_string()],
            )
            .unwrap();
            raw.execute(
                "UPDATE runs SET role = ?1 WHERE run = 'run-20261202-100100-aaaa'",
                [later.to_string()],
            )
            .unwrap();
            let rounds = facts(&path);
            let actual = rounds.first().unwrap();
            assert_eq!(
                (&actual.owner, actual.role, actual.cli, &actual.owner_runs),
                (
                    &"claude-1".parse().unwrap(),
                    first,
                    CliKind::Claude,
                    &vec![RunSpan {
                        started: stamp("2026-12-02T10:00:30Z"),
                        ended: Some(stamp("2026-12-02T12:55:00Z")),
                    }]
                ),
                "earlier {first}, later {later}",
            );
        }
    }
}

#[test]
fn handovers_at_opening_and_closure_are_included() {
    for (at, owner_done_before) in [("2026-12-02T10:00:00Z", false), ("2026-12-02T13:00:00Z", true)] {
        let (_dir, path, _db) = profile_history();
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute(
            "UPDATE daemon_logs SET first_at = ?1, at = ?1 WHERE substr(at, 1, 19) = '2026-12-03T10:00:00'",
            [at],
        )
        .unwrap();
        let mut expected = round_a();
        expected.handovers = vec![HandoverFact {
            reason: HandoverReason::Known(Trouble::RoundOverdue),
            owner_done_before,
        }];
        assert_eq!(facts(&path).first(), Some(&expected), "handover at {at}");
    }
}

#[test]
fn other_task_handovers_questions_controls_and_gates_are_excluded() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch("
        UPDATE runs SET agent = 'codex-1' WHERE run = 'run-20261202-100030-aaaa';
        UPDATE daemon_logs SET first_at = '2026-12-02T10:10:00Z', at = '2026-12-02T10:10:00Z', task = 'task-20261202-090000-cccc'
        WHERE substr(at, 1, 19) = '2026-12-03T10:00:00';
        INSERT INTO history_records (kind, at, team, payload, cut)
        SELECT kind, '2026-12-02T10:31:00Z', team, json_set(payload, '$.task', 'task-20261202-090000-cccc'), cut
        FROM history_records WHERE kind = 'question_asked';
        INSERT INTO history_record_rounds VALUES (last_insert_rowid(), 1, 'round-20261202-100000-aaaa');
        INSERT INTO history_records (kind, at, team, payload, cut)
        SELECT kind, '2026-12-02T10:36:00Z', team, json_set(payload, '$.target.task', 'task-20261202-090000-cccc', '$.tasks', json_array('task-20261202-090000-cccc')), cut
        FROM history_records WHERE kind = 'controlled';
        INSERT INTO history_record_rounds VALUES (last_insert_rowid(), 1, 'round-20261202-100000-aaaa');
        INSERT INTO history_records (kind, at, team, payload, cut)
        SELECT kind, '2026-12-02T10:38:00Z', team, json_set(payload, '$.task', 'task-20261202-090000-cccc'), cut
        FROM history_records WHERE kind = 'gate' AND json_extract(payload, '$.record.result.outcome.kind') = 'failed';
        INSERT INTO history_record_rounds VALUES (last_insert_rowid(), 1, 'round-20261202-100000-aaaa');
    ").unwrap();
    let rounds = facts(&path);
    let actual = rounds.first().unwrap();
    assert_eq!(
        (
            actual.gates_failed_before_pass,
            actual.questions,
            actual.controls,
            &actual.handovers
        ),
        (1, 1, 1, &vec![]),
    );
}

#[test]
fn timed_out_gate_before_the_first_pass_counts_as_a_failure() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute(
        "UPDATE history_records SET payload = json_set(payload, '$.record.result.outcome', json_object('kind', 'timed_out')) WHERE kind = 'gate' AND json_extract(payload, '$.record.result.outcome.kind') = 'failed'",
        [],
    ).unwrap();
    assert_eq!(facts(&path).first(), Some(&round_a()));
}

#[test]
fn other_task_passed_gate_does_not_stop_owner_failure_count() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch(
        "
        INSERT INTO history_records (kind, at, team, payload, cut)
        SELECT kind, '2026-12-02T10:39:00Z', team, json_set(payload, '$.task', 'task-20261202-090000-cccc'), cut
        FROM history_records WHERE kind = 'gate' AND json_extract(payload, '$.record.result.outcome.kind') = 'passed';
        INSERT INTO history_record_rounds VALUES (last_insert_rowid(), 1, 'round-20261202-100000-aaaa');
    ",
    )
    .unwrap();
    assert_eq!(facts(&path).first(), Some(&round_a()));
}

#[test]
fn model_facts_between_within_returns_the_same_facts_within_a_large_budget() {
    let (_dir, path, _db) = profile_history();
    let reader = Reader::open(&path).unwrap();

    let (rounds, runs) = reader
        .model_facts_between_within(stamp(FROM), stamp(TO), 1_000_000, &|| false)
        .unwrap();

    assert_eq!(rounds, facts(&path));
    assert_eq!(runs, reader.run_facts_between(stamp(FROM), stamp(TO)).unwrap());
}

#[test]
fn model_facts_between_within_refuses_an_oversized_range_before_decoding() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute(
        "UPDATE runs SET agent = 'Not A Name' WHERE run = 'run-20261203-090100-eeee'",
        [],
    )
    .unwrap();
    drop(raw);
    let reader = Reader::open(&path).unwrap();

    let error = reader
        .model_facts_between_within(stamp(FROM), stamp(TO), 2_000, &|| false)
        .expect_err("the runs pass the budget before the invalid agent is decoded");

    assert!(matches!(error, ReadError::TooLarge { limit: 2_000 }), "{error:?}");
}

#[test]
fn model_facts_between_within_refuses_oversized_round_event_payloads_before_decoding() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch(
        "PRAGMA ignore_check_constraints = ON;
         DROP TRIGGER history_search_update;",
    )
    .unwrap();
    raw.execute(
        "UPDATE history_records SET payload = CAST(?1 AS TEXT) WHERE payload IS NOT NULL",
        rusqlite::params![vec![0xffu8; 100_000]],
    )
    .unwrap();
    drop(raw);
    let reader = Reader::open(&path).unwrap();

    let error = reader
        .model_facts_between_within(stamp(FROM), stamp(TO), 50_000, &|| false)
        .expect_err("the round event payloads pass the budget before decoding");

    assert!(matches!(error, ReadError::TooLarge { limit: 50_000 }), "{error:?}");
}

#[test]
fn model_facts_between_within_refuses_oversized_handover_fields_before_decoding() {
    let (_dir, path, _db) = profile_history();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch("PRAGMA ignore_check_constraints = ON").unwrap();
    raw.execute(
        "UPDATE daemon_logs SET fields = CAST(?1 AS TEXT) WHERE event = 'task_handed_over'",
        rusqlite::params![vec![0xffu8; 100_000]],
    )
    .unwrap();
    drop(raw);
    let reader = Reader::open(&path).unwrap();

    let error = reader
        .model_facts_between_within(stamp(FROM), stamp(TO), 50_000, &|| false)
        .expect_err("the handover fields pass the budget before decoding");

    assert!(matches!(error, ReadError::TooLarge { limit: 50_000 }), "{error:?}");
}

#[test]
fn model_facts_between_within_stops_when_cancelled() {
    let (_dir, path, _db) = profile_history();
    let reader = Reader::open(&path).unwrap();

    let error = reader
        .model_facts_between_within(stamp(FROM), stamp(TO), 1_000_000, &|| true)
        .expect_err("the read is cancelled");

    assert!(matches!(error, ReadError::Cancelled), "{error:?}");
}
