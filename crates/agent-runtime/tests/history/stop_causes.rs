//! Stop causes preserve the meaning of stopped runs across schema upgrades.

use agent_core::state::RunEnd;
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
    assert_eq!(version, 66);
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
