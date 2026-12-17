//! A history written before version 87 keeps its log rows and admits the event `verify_checkout_removed` once upgraded.

use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

use super::support::roomy;

#[test]
fn version_86_history_keeps_logs_and_accepts_verify_checkout_removed_after_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let old: Vec<_> = MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| migration.version <= 86)
        .collect();
    drop(HistoryDb::open_with(&path, &old, roomy()).unwrap());
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "INSERT INTO daemon_logs VALUES (1, '2026-12-17T09:00:00Z', '2026-12-17T09:00:00Z', 'info', \
             'agent::daemon', 'gate_triage_asked', NULL, NULL, NULL, 'retained event', '{}', 1, '');",
        )
        .unwrap();
    drop(connection);
    let before = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(before.len(), 1);

    drop(HistoryDb::open(&path, roomy()).unwrap());

    assert_eq!(Reader::open(&path).unwrap().daemon_logs().unwrap(), before);
    let connection = Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, MIGRATIONS.last().unwrap().version);
    let inserted = connection.execute(
        "INSERT INTO daemon_logs VALUES (2, '2026-12-17T09:00:01Z', '2026-12-17T09:00:01Z', 'info', \
         'agent::daemon', 'verify_checkout_removed', NULL, 'task-20261217-090000-aaaa', NULL, \
         'verification checkout removed', '{}', 1, '');",
        [],
    );
    assert!(
        matches!(inserted, Ok(1)),
        "the upgraded schema must accept verify_checkout_removed: {inserted:?}"
    );
}
