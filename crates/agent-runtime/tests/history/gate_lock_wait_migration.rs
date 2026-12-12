//! Migration 73 admits `gate_lock_wait_expired` and keeps the logs of a version 72 history.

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
        module: "agent::daemon::gate".to_owned(),
        event,
        team: None,
        task: None,
        message: message.to_owned(),
        fields: BTreeMap::new(),
        cut: Cut::default(),
    }
}

#[test]
fn a_version_71_history_keeps_its_logs_and_accepts_gate_lock_wait_expired_after_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let mut old = HistoryDb::open_with(&path, &MIGRATIONS[..72], roomy()).unwrap();
    old.write_logs(&[
        record(LogEvent::ControlRefused, "kept from version 71"),
        record(LogEvent::GitBoundaryRefused, "kept from version 72"),
    ])
    .unwrap();
    drop(old);

    let mut upgraded = HistoryDb::open(&path, roomy()).unwrap();
    upgraded
        .write_logs(&[record(LogEvent::GateLockWaitExpired, "waited too long for the lock")])
        .unwrap();
    drop(upgraded);

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let messages: Vec<_> = logs.iter().map(|entry| entry.message().to_owned()).collect();
    assert_eq!(
        messages,
        [
            "kept from version 71",
            "kept from version 72",
            "waited too long for the lock",
        ]
    );
}
