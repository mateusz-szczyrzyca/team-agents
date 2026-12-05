//! A history written before version 54 keeps its log rows and admits the event `commit_refused_foreign_merge` once
//! upgraded, at the level the event itself names.

use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

use super::support::roomy;

/// The row of `daemon_logs` written before the upgrade, which must survive it.
const KEPT: &str = "INSERT INTO daemon_logs VALUES (1, '2026-04-13T09:00:00Z', '2026-04-13T09:00:00Z', 'warn', \
                    'agent::daemon', 'bus_down', NULL, NULL, NULL, 'retained warning', '{}', 1, '');";

/// The row of `commit_refused_foreign_merge`, refused by the CHECK of a schema that does not know it yet.
const REFUSED: &str = "INSERT INTO daemon_logs VALUES (2, '2026-04-13T09:00:01Z', '2026-04-13T09:00:01Z', 'warn', \
                       'agent::daemon', 'commit_refused_foreign_merge', NULL, NULL, NULL, 'refused', '{}', 1, '');";

#[test]
fn version_52_history_keeps_logs_and_accepts_the_refused_foreign_merge_event_after_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let old: Vec<_> = MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| migration.version <= 52)
        .collect();
    drop(HistoryDb::open_with(&path, &old, roomy()).unwrap());
    let connection = Connection::open(&path).unwrap();
    connection.execute_batch(KEPT).unwrap();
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
    let inserted = connection.execute(REFUSED, []);
    assert!(
        matches!(inserted, Ok(1)),
        "the upgraded schema must accept commit_refused_foreign_merge: {inserted:?}"
    );
}
