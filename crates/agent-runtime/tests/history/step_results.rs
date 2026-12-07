//! A step that is the result of a call: written and read with every field, and a history made before results existed
//! reads as it did and takes them after its migration.

use std::time::Duration;

use agent_core::cli::{ActivityEvent, CallOutcome, CallResult};
use agent_core::history::{Record, Step};
use agent_core::ids::RunId;
use agent_runtime::history::{HistoryDb, Reader, Store};
use rusqlite::Connection;

use super::support::{complete, database, roomy};

/// The result of the step `call`, with the label `label`.
fn ended(call: u32, label: &str, result: CallResult) -> ActivityEvent {
    ActivityEvent::Ended {
        call: call.try_into().unwrap(),
        label: label.to_owned(),
        result,
    }
}

#[test]
fn a_result_is_written_and_read_back_with_every_field() {
    let (_dir, path, mut db) = database();
    let world = complete(91_001);
    db.write(&world.records()).unwrap();
    let run = world.runs[0].start.run.clone();
    let first = u32::try_from(world.runs[0].steps.len()).unwrap() + 1;
    let events = [
        ended(
            1,
            "command: cargo test",
            CallResult {
                outcome: CallOutcome::Ok,
                exit_code: Some(0),
                duration: Some(Duration::from_millis(3200)),
                failure: None,
            },
        ),
        ended(
            1,
            "command: cargo test — ünï",
            CallResult {
                outcome: CallOutcome::Failed,
                exit_code: Some(101),
                duration: None,
                failure: Some("error: boom".to_owned()),
            },
        ),
        ended(
            2,
            "tool call: Read /w/a.rs",
            CallResult {
                outcome: CallOutcome::Ok,
                exit_code: None,
                duration: None,
                failure: None,
            },
        ),
        ended(
            2,
            "tool call: Read /w/a.rs",
            CallResult {
                outcome: CallOutcome::Failed,
                exit_code: None,
                duration: Some(Duration::ZERO),
                failure: None,
            },
        ),
    ];
    let steps: Vec<Step> = events
        .iter()
        .zip(first..)
        .map(|(event, number)| Step {
            run: run.clone(),
            number: number.try_into().unwrap(),
            at: world.runs[0].steps[0].at,
            event: event.clone(),
        })
        .collect();
    let records: Vec<Record> = steps.iter().map(|step| Record::Step(Box::new(step.clone()))).collect();

    db.write(&records).unwrap();

    let read = Reader::open(&path).unwrap().steps(&run).unwrap();
    let results: Vec<Step> = read
        .into_iter()
        .skip(world.runs[0].steps.len())
        .map(|row| row.value)
        .collect();
    assert_eq!(results, steps);
}

/// A history in the shape the version before results made, with one command step of a run.
fn legacy() -> (tempfile::TempDir, std::path::PathBuf, RunId) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("../fixtures/history-before-step-results.sql"))
        .unwrap();
    raw.execute_batch(
        "INSERT INTO runs (run, team, task, at, agent, tier, cli, role, why, prompt, worktree, branch, cut) \
         VALUES ('run-20261126-100000-r1r1', 'team-20261126-100000-t1t1', 'task-20261126-100000-k1k1', \
         '2026-04-13T08:59:00Z', 'claude-1', 'normal', 'claude', 'solo', 'first_run', 'p', '/w', 'b', '');",
    )
    .unwrap();
    raw.execute_batch(
        "INSERT INTO steps (run, n, at, kind, text, cut) \
         VALUES ('run-20261126-100000-r1r1', 1, '2026-04-13T09:00:00Z', 'command', 'cargo test', '');",
    )
    .unwrap();
    (dir, path, "run-20261126-100000-r1r1".parse().unwrap())
}

#[test]
fn a_history_before_results_reads_its_steps_as_it_did_and_after_its_migration_too() {
    let (_dir, path, run) = legacy();
    let before = Reader::open(&path).unwrap().steps(&run).unwrap();

    drop(HistoryDb::open(&path, roomy()).unwrap());

    let after = Reader::open(&path).unwrap().steps(&run).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].value.event, ActivityEvent::Command("cargo test".to_owned()));
    assert_eq!(after, before);
}

#[test]
fn a_migrated_history_takes_a_result_and_refuses_result_columns_on_another_kind() {
    let (_dir, path, run) = legacy();
    drop(HistoryDb::open(&path, roomy()).unwrap());
    let raw = Connection::open(&path).unwrap();

    let result = raw.execute(
        "INSERT INTO steps (run, n, at, kind, text, cut, call, outcome, exit_code, duration_ms) \
         VALUES ('run-20261126-100000-r1r1', 2, '2026-04-13T09:00:01Z', 'result', 'command: cargo test', '', 1, 'ok', 0, 1500)",
        [],
    );
    let refused = raw.execute(
        "INSERT INTO steps (run, n, at, kind, text, cut, call) \
         VALUES ('run-20261126-100000-r1r1', 3, '2026-04-13T09:00:02Z', 'command', 'ls', '', 1)",
        [],
    );

    assert!(matches!(result, Ok(1)), "{result:?}");
    assert!(
        matches!(refused, Err(rusqlite::Error::SqliteFailure(..))),
        "{refused:?}"
    );
    let read = Reader::open(&path).unwrap().steps(&run).unwrap();
    assert_eq!(
        read[1].value.event,
        ended(
            1,
            "command: cargo test",
            CallResult {
                outcome: CallOutcome::Ok,
                exit_code: Some(0),
                duration: Some(Duration::from_millis(1500)),
                failure: None,
            }
        )
    );
}

#[test]
fn a_restart_between_a_call_and_its_result_loses_neither_and_repeats_neither() {
    let (_dir, path, mut db) = database();
    let world = complete(91_002);
    db.write(&world.records()).unwrap();
    let run = world.runs[0].start.run.clone();
    let at = world.runs[0].steps[0].at;
    let call = u32::try_from(world.runs[0].steps.len()).unwrap() + 1;
    let step = |number: u32, event: ActivityEvent| {
        Record::Step(Box::new(Step {
            run: run.clone(),
            number: number.try_into().unwrap(),
            at,
            event,
        }))
    };
    db.write(&[step(call, ActivityEvent::Command("cargo test".to_owned()))])
        .unwrap();
    let seen_before_restart = Reader::open(&path).unwrap().steps(&run).unwrap().len();

    // The daemon stops here and starts again on the same history; the end of the call is recorded afterwards.
    drop(db);
    let mut db = HistoryDb::open(&path, roomy()).unwrap();
    db.write(&[step(
        call + 1,
        ended(
            call,
            "command: cargo test",
            CallResult {
                outcome: CallOutcome::Ok,
                exit_code: Some(0),
                duration: None,
                failure: None,
            },
        ),
    )])
    .unwrap();

    let read = Reader::open(&path).unwrap().steps(&run).unwrap();
    let numbers: Vec<u32> = read.iter().map(|row| row.value.number.get()).collect();
    let expected: Vec<u32> = (1..=call + 1).collect();
    assert_eq!(seen_before_restart, usize::try_from(call).unwrap());
    assert_eq!(numbers, expected);
    let results = read
        .iter()
        .filter(|row| matches!(row.value.event, ActivityEvent::Ended { .. }))
        .count();
    assert_eq!(results, 1);
}

#[test]
fn a_row_of_another_kind_with_a_result_column_is_refused_when_read() {
    let (_dir, path, run) = legacy();
    drop(HistoryDb::open(&path, roomy()).unwrap());
    let raw = Connection::open(&path).unwrap();
    // The constraints of the table refuse such a row; a file that was edited by hand does not.
    raw.execute_batch("PRAGMA ignore_check_constraints = ON;").unwrap();
    for (n, column, value) in [
        (2, "call", "1"),
        (3, "outcome", "'ok'"),
        (4, "exit_code", "0"),
        (5, "duration_ms", "5"),
    ] {
        raw.execute(
            &format!(
                "INSERT INTO steps (run, n, at, kind, text, cut, {column}) \
                 VALUES ('run-20261126-100000-r1r1', {n}, '2026-04-13T09:00:01Z', 'command', 'ls', '', {value})"
            ),
            [],
        )
        .unwrap();
    }

    let read = Reader::open(&path).unwrap().steps(&run);

    assert!(read.is_err(), "{read:?}");
}

#[test]
fn each_result_column_of_a_row_of_another_kind_is_refused_by_its_own_name() {
    for (column, value) in [
        ("call", "1"),
        ("outcome", "'ok'"),
        ("exit_code", "0"),
        ("duration_ms", "5"),
    ] {
        let (_dir, path, run) = legacy();
        drop(HistoryDb::open(&path, roomy()).unwrap());
        let raw = Connection::open(&path).unwrap();
        // The constraints of the table refuse such a row; a file that was edited by hand does not.
        raw.execute_batch("PRAGMA ignore_check_constraints = ON;").unwrap();
        raw.execute(
            &format!(
                "INSERT INTO steps (run, n, at, kind, text, cut, {column}) \
                 VALUES ('run-20261126-100000-r1r1', 2, '2026-04-13T09:00:01Z', 'command', 'ls', '', {value})"
            ),
            [],
        )
        .unwrap();

        let read = Reader::open(&path).unwrap().steps(&run);

        assert!(
            matches!(
                &read,
                Err(agent_runtime::history::ReadError::Value { table: "steps", column: refused, .. }) if *refused == column
            ),
            "{column}: {read:?}"
        );
    }
}
