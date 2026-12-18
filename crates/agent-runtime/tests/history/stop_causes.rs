//! Stop causes preserve the meaning of stopped runs across schema upgrades.

use agent_core::state::RunEnd;
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};

use super::support::roomy;

#[test]
fn version_65_stops_upgrade_to_66_without_inventing_a_cause() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(include_str!("../fixtures/history-before-stop-causes.sql"))
        .unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 65);
    drop(connection);
    let run = "run-20261117-120000-a1b2".parse().unwrap();
    let before = Reader::open(&path).unwrap().run(&run).unwrap().unwrap();
    assert_eq!(before.end.as_ref().unwrap().value.end, RunEnd::Stopped);
    assert_eq!(before.stop_cause, None);

    drop(HistoryDb::open(&path, roomy()).unwrap());

    let connection = rusqlite::Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, MIGRATIONS.last().unwrap().version);
    let after = Reader::open(&path).unwrap().run(&run).unwrap().unwrap();
    assert_eq!(after, before);
}

#[test]
fn persisted_stop_causes_are_read_as_typed_causes() {
    use agent_core::state::StopCause;

    for cause in [
        StopCause::CommitCut,
        StopCause::RoundOverdue,
        StopCause::LeadShift,
        StopCause::Swap,
        StopCause::OutsideRound,
        StopCause::SilentOpinion,
        StopCause::Investigation,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(include_str!("../fixtures/history-before-stop-causes.sql"))
            .unwrap();
        drop(connection);
        drop(HistoryDb::open(&path, roomy()).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute(
                "INSERT INTO run_stop_causes (run, cause) VALUES (?1, ?2)",
                ["run-20261117-120000-a1b2", cause.as_str()],
            )
            .unwrap();
        drop(connection);

        let run = Reader::open(&path)
            .unwrap()
            .run(&"run-20261117-120000-a1b2".parse().unwrap())
            .unwrap()
            .unwrap();

        assert_eq!(run.stop_cause, Some(cause));
    }
}

#[test]
fn a_tampered_stop_cause_reports_its_run_and_column() {
    use agent_runtime::history::{ReadError, ValueProblem};
    for cause in ["human", "unknown", "остановка"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(include_str!("../fixtures/history-before-stop-causes.sql"))
            .unwrap();
        drop(connection);
        drop(HistoryDb::open(&path, roomy()).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch("PRAGMA ignore_check_constraints = ON;")
            .unwrap();
        connection
            .execute(
                "INSERT INTO run_stop_causes (run, cause) VALUES (?1, ?2)",
                ["run-20261117-120000-a1b2", cause],
            )
            .unwrap();
        drop(connection);
        let error = Reader::open(&path)
            .unwrap()
            .run(&"run-20261117-120000-a1b2".parse().unwrap())
            .unwrap_err();
        assert!(
            matches!(error, ReadError::Value {table: "run_stop_causes", column: "cause", key, source: ValueProblem::Rule {..}} if key == "run-20261117-120000-a1b2")
        );
    }
}

#[test]
fn a_written_stop_cause_round_trips_in_run_team_round_and_json_readers() {
    use agent_core::history::{Cut, Record};
    use agent_core::state::StopCause;
    use agent_runtime::history::Store;
    for cause in [
        StopCause::CommitCut,
        StopCause::RoundOverdue,
        StopCause::LeadShift,
        StopCause::Swap,
        StopCause::OutsideRound,
        StopCause::SilentOpinion,
        StopCause::Investigation,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let mut world = super::support::complete(509);
        world.runs[0].end.as_mut().unwrap().end = RunEnd::Stopped;
        let run = &world.runs[0];
        let record = Record::RunStopCause {
            run: run.start.run.clone(),
            cause,
        };
        let mut db = HistoryDb::open(&path, roomy()).unwrap();
        db.write(&world.records()).unwrap();
        db.write(std::slice::from_ref(&record)).unwrap();
        let reader = Reader::open(&path).unwrap();
        assert_eq!(reader.run(&run.start.run).unwrap().unwrap().stop_cause, Some(cause));
        let records = reader.team_records(&world.team.team).unwrap();
        let stored = records.last().unwrap();
        assert_eq!(stored.record, record);
        assert_eq!(stored.at, run.end.as_ref().unwrap().at);
        assert_eq!(stored.rounds, run.start.rounds);
        assert_eq!(stored.cut, Cut::default());
        for round in &run.start.rounds {
            assert_eq!(reader.round_records(round).unwrap().last(), Some(stored));
        }
        let json = agent_core::story::json_lines(
            std::slice::from_ref(stored),
            &agent_core::story::Selection::Team(world.team.team.clone()),
        );
        let value: serde_json::Value = serde_json::from_str(&json[0]).unwrap();
        assert_eq!(value["kind"], "run_stop_cause");
        assert_eq!(
            value["record"],
            serde_json::json!({"run": run.start.run.as_str(), "cause": cause.as_str()})
        );
        db.write(std::slice::from_ref(&record)).unwrap();
        assert_eq!(reader.team_records(&world.team.team).unwrap(), records);
    }
}

#[test]
fn retention_removes_the_stop_cause_with_its_expired_run() {
    use agent_core::history::{EventRecord, HistoryEvent, Record};
    use agent_core::state::{RoundEnd, StopCause};
    use agent_runtime::history::{Retention, Store};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let world = super::support::complete(510);
    let mut db = HistoryDb::open(&path, roomy()).unwrap();
    db.write(&world.records()).unwrap();
    db.write(&[Record::RunStopCause {
        run: world.runs[0].start.run.clone(),
        cause: StopCause::CommitCut,
    }])
    .unwrap();
    for round in &world.rounds {
        db.write(&[Record::Event(Box::new(EventRecord {
            at: super::support::at(2000, 0),
            team: world.team.team.clone(),
            rounds: vec![round.round.clone()],
            event: HistoryEvent::RoundClosed {
                round: round.round.clone(),
                end: RoundEnd::Merged,
            },
        }))])
        .unwrap();
    }
    let retained = db.retain(&Retention {
        closed_before: Some(super::support::at(2000, 1)),
        logs_before: None,
        home: dir.path().to_path_buf(),
    });
    assert!(matches!(retained, Ok(())), "{retained:?}");
    let raw = rusqlite::Connection::open(&path).unwrap();
    let count: i64 = raw
        .query_row("SELECT count(*) FROM run_stop_causes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(
        Reader::open(&path).unwrap().run(&world.runs[0].start.run).unwrap(),
        None
    );
}

#[test]
fn a_stop_cause_written_before_the_end_uses_the_end_time_in_the_ledger() {
    use agent_core::history::{Record, RunEndRecord};
    use agent_core::state::StopCause;
    use agent_runtime::history::Store;
    let (_dir, path, mut db) = super::support::database();
    let mut world = super::support::complete(511);
    let start = world.runs[0].start.clone();
    let end = RunEndRecord {
        run: start.run.clone(),
        at: super::support::at(2000, 0),
        end: RunEnd::Stopped,
        final_message: None,
    };
    assert!(end.at > start.at);
    world.runs.clear();
    db.write(&world.records()).unwrap();
    db.write(&[Record::Run(Box::new(start.clone()))]).unwrap();
    let cause = Record::RunStopCause {
        run: start.run,
        cause: StopCause::CommitCut,
    };
    db.write(std::slice::from_ref(&cause)).unwrap();
    let reader = Reader::open(&path).unwrap();
    let before = reader.team_records(&world.team.team).unwrap();
    assert_eq!(before.last().unwrap().at, start.at);
    db.write(&[Record::RunEnd(Box::new(end.clone()))]).unwrap();

    let records = reader.team_records(&world.team.team);
    assert!(
        matches!(&records, Ok(rows) if rows.iter().any(|row| row.record == cause)),
        "{records:?}"
    );
    let records = records.unwrap();
    let stored = records.iter().find(|stored| stored.record == cause).unwrap();
    assert_eq!(stored.at, end.at);
    assert_eq!(stored.sequence, before.last().unwrap().sequence);
    assert_eq!(stored.rounds, start.rounds);
    for round in &start.rounds {
        assert_eq!(
            reader
                .round_records(round)
                .unwrap()
                .iter()
                .find(|row| row.record == cause),
            Some(stored)
        );
    }
}

#[test]
fn worker_seconds_stop_cause_round_trips_in_history() {
    use agent_core::history::{Cut, Record};
    use agent_core::state::StopCause;
    use agent_runtime::history::Store;
    let cause = StopCause::WorkerSeconds;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let mut world = super::support::complete(512);
    world.runs[0].end.as_mut().unwrap().end = RunEnd::Stopped;
    let run = &world.runs[0];
    let record = Record::RunStopCause {
        run: run.start.run.clone(),
        cause,
    };
    let mut db = HistoryDb::open(&path, roomy()).unwrap();
    db.write(&world.records()).unwrap();
    db.write(std::slice::from_ref(&record)).unwrap();
    let reader = Reader::open(&path).unwrap();
    assert_eq!(reader.run(&run.start.run).unwrap().unwrap().stop_cause, Some(cause));
    let records = reader.team_records(&world.team.team).unwrap();
    let stored = records.last().unwrap();
    assert_eq!(stored.record, record);
    assert_eq!(stored.at, run.end.as_ref().unwrap().at);
    assert_eq!(stored.rounds, run.start.rounds);
    assert_eq!(stored.cut, Cut::default());
    for round in &run.start.rounds {
        assert_eq!(reader.round_records(round).unwrap().last(), Some(stored));
    }
    let json = agent_core::story::json_lines(
        std::slice::from_ref(stored),
        &agent_core::story::Selection::Team(world.team.team.clone()),
    );
    let value: serde_json::Value = serde_json::from_str(&json[0]).unwrap();
    assert_eq!(value["kind"], "run_stop_cause");
    assert_eq!(
        value["record"],
        serde_json::json!({"run": run.start.run.as_str(), "cause": cause.as_str()})
    );
    db.write(std::slice::from_ref(&record)).unwrap();
    assert_eq!(reader.team_records(&world.team.team).unwrap(), records);
}

#[test]
fn version_89_history_keeps_a_stop_cause_and_accepts_worker_seconds_after_upgrade() {
    use agent_core::history::Record;
    use agent_core::state::StopCause;
    use agent_runtime::history::Store;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(include_str!("../fixtures/history-v89-before-worker-seconds.sql"))
        .unwrap();
    drop(connection);
    let run = "run-20261117-120000-a1b2".parse().unwrap();
    let before = Reader::open(&path).unwrap().run(&run).unwrap().unwrap();
    assert_eq!(before.stop_cause, Some(StopCause::CommitCut));

    let mut db = HistoryDb::open(&path, roomy()).unwrap();
    let after = Reader::open(&path).unwrap().run(&run).unwrap().unwrap();
    assert_eq!(after.stop_cause, Some(StopCause::CommitCut));
    db.write(&[Record::RunStopCause {
        run,
        cause: StopCause::WorkerSeconds,
    }])
    .unwrap();

    let reader = Reader::open(&path).unwrap();
    let run = "run-20261117-120000-a1b2".parse().unwrap();
    assert_eq!(
        reader.run(&run).unwrap().unwrap().stop_cause,
        Some(StopCause::CommitCut),
        "the first recorded cause is kept"
    );
}
