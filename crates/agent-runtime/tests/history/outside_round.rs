//! A history written before version 48 keeps its log rows and admits the event of a run stopped outside an open round
//! once upgraded.

use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

use super::support::roomy;

#[test]
fn version_47_history_keeps_logs_and_accepts_run_outside_round_after_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let old: Vec<_> = MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| migration.version <= 47)
        .collect();
    drop(HistoryDb::open_with(&path, &old, roomy()).unwrap());
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "INSERT INTO daemon_logs VALUES (1, '2026-04-13T09:00:00Z', '2026-04-13T09:00:00Z', 'warn', \
             'agent::daemon', 'bus_down', NULL, NULL, NULL, 'retained warning', '{}', 1, '');",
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
        "INSERT INTO daemon_logs VALUES (2, '2026-04-13T09:00:01Z', '2026-04-13T09:00:01Z', 'info', \
         'agent::daemon', 'run_outside_round', NULL, NULL, NULL, 'a run outside a round', '{}', 1, '');",
        [],
    );
    assert!(
        matches!(inserted, Ok(1)),
        "the upgraded schema must accept run_outside_round: {inserted:?}"
    );
}
