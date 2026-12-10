//! Migration 68 admits `bus_host_failed` and keeps the logs of a version 67 history.

use std::collections::BTreeMap;

use agent_core::history::Cut;
use agent_core::log::{LogEvent, LogRecord};
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader, Store};

use super::support::{at, roomy};

/// A daemon log record of `event` with `message`, without a team or task scope.
fn record(event: LogEvent, message: &str) -> LogRecord {
    LogRecord {
        at: at(1, 0),
        module: "agent::daemon".to_owned(),
        event,
        team: None,
        task: None,
        message: message.to_owned(),
        fields: BTreeMap::new(),
        cut: Cut::default(),
    }
}

#[test]
fn a_version_67_history_keeps_its_logs_and_accepts_bus_host_failed_after_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let mut old = HistoryDb::open_with(&path, &MIGRATIONS[..67], roomy()).unwrap();
    old.write_logs(&[record(LogEvent::BusDown, "kept from version 67")])
        .unwrap();
    drop(old);

    let mut upgraded = HistoryDb::open(&path, roomy()).unwrap();
    upgraded
        .write_logs(&[record(LogEvent::BusHostFailed, "bus unavailable")])
        .unwrap();
    drop(upgraded);

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let messages: Vec<_> = logs.iter().map(|entry| entry.message().to_owned()).collect();
    assert_eq!(messages, ["kept from version 67", "bus unavailable"]);
}
