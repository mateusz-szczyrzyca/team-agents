//! How a run's process ended is kept in `run_exits`, outside the ledger: written once per run, read back as the engine
//! saw it, expired with its run, and absent from a history made before version 42.

use agent_core::history::{EventRecord, HistoryEvent, Record};
use agent_core::ids::RunId;
use agent_core::state::RoundEnd;
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, ReadError, Reader, Retention, RunExitRecord, Store, ValueProblem};
use agent_runtime::process::ExitReport;
use std::str::FromStr;

use super::support::{at, complete, database, roomy};

/// The exit of one run as the history reads it back.
fn exit_of(path: &std::path::Path, run: &RunId) -> Option<ExitReport> {
    Reader::open(path)
        .unwrap()
        .run_exits(std::slice::from_ref(run))
        .unwrap()
        .remove(run)
}

#[test]
fn a_run_that_exited_keeps_its_code() {
    let (_dir, path, mut db) = database();
    let world = complete(1);
    db.write(&world.records()).unwrap();
    let run = world.runs[0].start.run.clone();

    db.write_exits(&[RunExitRecord {
        run: run.clone(),
        exit: ExitReport::Exited { code: 2 },
    }])
    .unwrap();

    assert_eq!(exit_of(&path, &run), Some(ExitReport::Exited { code: 2 }));
}

#[test]
fn a_run_a_signal_ended_keeps_its_signal() {
    let (_dir, path, mut db) = database();
    let world = complete(2);
    db.write(&world.records()).unwrap();
    let run = world.runs[0].start.run.clone();

    db.write_exits(&[RunExitRecord {
        run: run.clone(),
        exit: ExitReport::Signaled { signal: 15 },
    }])
    .unwrap();

    assert_eq!(exit_of(&path, &run), Some(ExitReport::Signaled { signal: 15 }));
}

#[test]
fn a_code_of_zero_is_kept_as_a_code() {
    let (_dir, path, mut db) = database();
    let world = complete(3);
    db.write(&world.records()).unwrap();
    let run = world.runs[0].start.run.clone();

    db.write_exits(&[RunExitRecord {
        run: run.clone(),
        exit: ExitReport::Exited { code: 0 },
    }])
    .unwrap();

    assert_eq!(exit_of(&path, &run), Some(ExitReport::Exited { code: 0 }));
}

#[test]
fn the_first_exit_of_a_run_stays() {
    let (_dir, path, mut db) = database();
    let world = complete(4);
    db.write(&world.records()).unwrap();
    let run = world.runs[0].start.run.clone();

    db.write_exits(&[RunExitRecord {
        run: run.clone(),
        exit: ExitReport::Exited { code: 1 },
    }])
    .unwrap();
    db.write_exits(&[RunExitRecord {
        run: run.clone(),
        exit: ExitReport::Signaled { signal: 9 },
    }])
    .unwrap();

    assert_eq!(exit_of(&path, &run), Some(ExitReport::Exited { code: 1 }));
}

#[test]
fn the_exits_of_many_runs_are_read_in_one_call_and_a_run_without_a_row_is_left_out() {
    let (_dir, path, mut db) = database();
    let world = complete(5);
    db.write(&world.records()).unwrap();
    let with = world.runs[0].start.run.clone();
    let without = RunId::from_str("run-20261112-100001-r1r1").unwrap();
    db.write_exits(&[RunExitRecord {
        run: with.clone(),
        exit: ExitReport::Exited { code: 7 },
    }])
    .unwrap();

    let found = Reader::open(&path)
        .unwrap()
        .run_exits(&[with.clone(), without])
        .unwrap();

    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [(with, ExitReport::Exited { code: 7 })]
    );
}

#[test]
fn an_exit_of_a_run_the_history_does_not_have_is_refused() {
    let (_dir, _path, mut db) = database();

    let result = db.write_exits(&[RunExitRecord {
        run: RunId::from_str("run-20261112-100001-r1r1").unwrap(),
        exit: ExitReport::Exited { code: 1 },
    }]);

    assert!(
        matches!(result, Err(agent_runtime::history::WriteError::Sqlite { .. })),
        "{result:?}"
    );
}

#[test]
fn a_history_before_version_42_has_no_exits_and_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(include_str!("fixtures/history-v41-before-run-exits.sql"))
        .unwrap();
    let run = RunId::from_str("run-20261112-100001-r1r1").unwrap();
    assert_eq!(
        Reader::open(&path)
            .unwrap()
            .run_exits(std::slice::from_ref(&run))
            .unwrap()
            .len(),
        0
    );

    drop(HistoryDb::open(&path, roomy()).unwrap());

    let raw = rusqlite::Connection::open(&path).unwrap();
    let version: u32 = raw.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
    let rows: i64 = raw
        .query_row("SELECT COUNT(*) FROM run_exits", [], |row| row.get(0))
        .unwrap();
    assert_eq!((version, rows), (MIGRATIONS.last().unwrap().version, 0));
    assert!(exit_of(&path, &run).is_none());
}

#[test]
fn the_table_refuses_a_row_with_both_a_code_and_a_signal_or_with_neither() {
    let (_dir, path, mut db) = database();
    let world = complete(6);
    db.write(&world.records()).unwrap();
    let run = world.runs[0].start.run.clone();
    let raw = rusqlite::Connection::open(&path).unwrap();

    for (code, signal) in [(Some(1), Some(15)), (None, None)] {
        let err = raw
            .execute(
                "INSERT INTO run_exits (run, code, signal) VALUES (?1, ?2, ?3)",
                rusqlite::params![run.as_str(), code, signal],
            )
            .expect_err("a run ended one way");
        assert!(matches!(
            err,
            rusqlite::Error::SqliteFailure(failure, _) if failure.code == rusqlite::ErrorCode::ConstraintViolation
        ));
    }
}

#[test]
fn a_row_with_both_columns_or_neither_is_refused_by_the_reader() {
    let (_dir, path, mut db) = database();
    let world = complete(7);
    db.write(&world.records()).unwrap();
    let run = world.runs[0].start.run.clone();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch(
        "DROP TABLE run_exits; \
         CREATE TABLE run_exits (run TEXT NOT NULL PRIMARY KEY, code INTEGER, signal INTEGER) STRICT, WITHOUT ROWID;",
    )
    .unwrap();

    for (code, signal) in [(Some(1), Some(15)), (None, None)] {
        raw.execute("DELETE FROM run_exits", []).unwrap();
        raw.execute(
            "INSERT INTO run_exits (run, code, signal) VALUES (?1, ?2, ?3)",
            rusqlite::params![run.as_str(), code, signal],
        )
        .unwrap();

        let err = Reader::open(&path)
            .unwrap()
            .run_exits(std::slice::from_ref(&run))
            .expect_err("a row of two ends or of none");

        assert!(
            matches!(
                &err,
                ReadError::Value {
                    table: "run_exits",
                    source: ValueProblem::Rule { .. },
                    ..
                }
            ),
            "{err:?}"
        );
    }
}

#[test]
fn an_expired_run_takes_its_exit_with_it() {
    let (_dir, path, mut db) = database();
    let mut old = complete(8);
    old.rounds.truncate(1);
    old.runs.truncate(1);
    old.runs[0].start.rounds = vec![old.rounds[0].round.clone()];
    db.write(&old.records()).unwrap();
    let run = old.runs[0].start.run.clone();
    db.write_exits(&[RunExitRecord {
        run: run.clone(),
        exit: ExitReport::Exited { code: 3 },
    }])
    .unwrap();
    db.write(&[Record::Event(Box::new(EventRecord {
        at: at(2000, 0),
        team: old.team.team.clone(),
        rounds: vec![old.rounds[0].round.clone()],
        event: HistoryEvent::RoundClosed {
            round: old.rounds[0].round.clone(),
            end: RoundEnd::Merged,
        },
    }))])
    .unwrap();
    assert_eq!(exit_of(&path, &run), Some(ExitReport::Exited { code: 3 }));

    db.retain(&Retention {
        closed_before: Some(at(2000, 1)),
        logs_before: None,
        home: path.parent().unwrap().to_path_buf(),
    })
    .unwrap();

    let raw = rusqlite::Connection::open(&path).unwrap();
    let rows: (i64, i64) = raw
        .query_row(
            "SELECT (SELECT COUNT(*) FROM run_exits), (SELECT COUNT(*) FROM runs)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(rows, (0, 0));
}

/// The history of `path` with a `run_exits` table that has no foreign key, so that a test can put rows of runs it does
/// not write into the history.
fn loose_table(path: &std::path::Path) -> rusqlite::Connection {
    let raw = rusqlite::Connection::open(path).unwrap();
    raw.execute_batch(
        "DROP TABLE run_exits; \
         CREATE TABLE run_exits (run TEXT NOT NULL PRIMARY KEY, code INTEGER, signal INTEGER) STRICT, WITHOUT ROWID;",
    )
    .unwrap();
    raw
}

#[test]
fn a_number_that_is_no_code_and_a_number_that_is_no_signal_are_refused_by_the_reader() {
    let (_dir, path, _db) = database();
    let run = RunId::from_str("run-20261112-100001-r1r1").unwrap();
    let raw = loose_table(&path);

    for (column, code, signal) in [
        ("code", Some(i64::MAX), None),
        ("code", Some(i64::MIN), None),
        ("signal", None, Some(i64::MAX)),
        ("signal", None, Some(i64::MIN)),
    ] {
        raw.execute("DELETE FROM run_exits", []).unwrap();
        raw.execute(
            "INSERT INTO run_exits (run, code, signal) VALUES (?1, ?2, ?3)",
            rusqlite::params![run.as_str(), code, signal],
        )
        .unwrap();

        let err = Reader::open(&path)
            .unwrap()
            .run_exits(std::slice::from_ref(&run))
            .expect_err("a number outside what a process reports");

        assert!(
            matches!(
                &err,
                ReadError::Value {
                    table: "run_exits",
                    column: found,
                    source: ValueProblem::Number(_),
                    ..
                } if *found == column
            ),
            "{err:?}"
        );
    }
}

#[test]
fn the_exits_of_more_runs_than_one_query_asks_for_are_all_read_and_the_runs_without_a_row_are_left_out() {
    let (_dir, path, _db) = database();
    let raw = loose_table(&path);
    // More than the 500 runs of one query, and more than two of them.
    let runs: Vec<RunId> = (0..1_300_u32)
        .map(|n| RunId::from_str(&format!("run-20261112-{:02}{:02}00-{n:04}", n / 60, n % 60)).unwrap())
        .collect();
    let mut expected = std::collections::BTreeMap::new();
    for (n, run) in (0_i32..).zip(&runs) {
        match n % 3 {
            0 => {
                raw.execute(
                    "INSERT INTO run_exits (run, code, signal) VALUES (?1, ?2, NULL)",
                    rusqlite::params![run.as_str(), n],
                )
                .unwrap();
                expected.insert(run.clone(), ExitReport::Exited { code: n });
            }
            1 => {
                raw.execute(
                    "INSERT INTO run_exits (run, code, signal) VALUES (?1, NULL, ?2)",
                    rusqlite::params![run.as_str(), n],
                )
                .unwrap();
                expected.insert(run.clone(), ExitReport::Signaled { signal: n });
            }
            _ => {}
        }
    }

    let found = Reader::open(&path).unwrap().run_exits(&runs).unwrap();

    assert_eq!(found, expected);
}
