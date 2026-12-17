//! Recent worker-request outcome queries against temporary histories.

use super::*;
use crate::history::{HistoryDb, Store, migrate};
use agent_core::history::MaxTextBytes;
use agent_core::log::LogRecord;
use serde_json::json;

/// One deterministic log record with the supplied worker-request fields.
fn ended(fields: serde_json::Value) -> LogRecord {
    LogRecord {
        at: "2026-12-17T07:00:00Z".parse().unwrap(),
        module: "agent::daemon::owner".to_owned(),
        event: LogEvent::WorkerRequestEnded,
        team: None,
        task: None,
        message: "worker request ended".to_owned(),
        fields: serde_json::from_value(fields).unwrap(),
        cut: Cut::default(),
    }
}

#[test]
fn worker_request_outcomes_come_oldest_first_and_skip_partial_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    db.write_logs(&[
        ended(json!({"worker":"worker-żółć", "request":"H1", "outcome":"brought"})),
        ended(json!({"request":"H2", "outcome":"report"})),
        ended(json!({"worker":"worker-b", "request":"H3", "outcome":"again"})),
    ])
    .unwrap();
    let reader = Reader::open(&path).unwrap();
    let first = WorkerRequestOutcome {
        worker: "worker-żółć".to_owned(),
        request: "H1".to_owned(),
        outcome: "brought".to_owned(),
    };
    let last = WorkerRequestOutcome {
        worker: "worker-b".to_owned(),
        request: "H3".to_owned(),
        outcome: "again".to_owned(),
    };
    assert_eq!(reader.worker_request_outcomes(3).unwrap(), vec![first, last.clone()]);
    assert_eq!(reader.worker_request_outcomes(1).unwrap(), vec![last.clone()]);
    assert_eq!(reader.worker_request_outcomes(2).unwrap(), vec![last]);
    assert_eq!(reader.worker_request_outcomes(0).unwrap(), vec![]);
}

#[test]
fn worker_request_outcomes_skip_missing_fields_and_other_events() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let mut unrelated = ended(json!({"worker":"a", "request":"H1", "outcome":"brought"}));
    unrelated.event = LogEvent::RunStarted;
    db.write_logs(&[
        unrelated,
        ended(json!({"worker":"a", "outcome":"report"})),
        ended(json!({"worker":"a", "request":"H2"})),
        ended(json!({"worker":null, "request":"H3", "outcome":"report"})),
    ])
    .unwrap();
    assert_eq!(
        Reader::open(&path).unwrap().worker_request_outcomes(10).unwrap(),
        vec![]
    );
}

#[test]
fn worker_request_outcomes_are_empty_before_daemon_logs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let mut raw = Connection::open(&path).unwrap();
    let old: Vec<_> = MIGRATIONS
        .iter()
        .filter(|migration| migration.version < DAEMON_LOGS_VERSION)
        .copied()
        .collect();
    migrate::apply(&mut raw, &old, &path).unwrap();
    assert_eq!(
        Reader::open(&path).unwrap().worker_request_outcomes(10).unwrap(),
        vec![]
    );
}

#[test]
fn worker_request_outcomes_report_database_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    let reader = Reader::open(&path).unwrap();
    Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE daemon_logs")
        .unwrap();
    assert!(matches!(
        reader.worker_request_outcomes(10),
        Err(ReadError::Query {
            table: "daemon_logs",
            ..
        })
    ));
}

#[cfg(target_pointer_width = "64")]
#[test]
fn worker_request_outcomes_report_an_unbindable_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    assert!(matches!(
        Reader::open(&path).unwrap().worker_request_outcomes(usize::MAX),
        Err(ReadError::Query {
            table: "daemon_logs",
            ..
        })
    ));
}
