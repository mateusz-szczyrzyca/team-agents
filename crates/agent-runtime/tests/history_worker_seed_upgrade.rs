//! Compatibility of the history migration that admits worker-plan seed events.

use agent_core::history::MaxTextBytes;
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

#[test]
fn upgrading_version_59_preserves_logs_and_admits_worker_seed_events() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let previous: Vec<_> = MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| migration.version <= 59)
        .collect();
    drop(HistoryDb::open_with(&path, &previous, MaxTextBytes::default()).unwrap());
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(
        "INSERT INTO daemon_logs VALUES (1, '2026-04-13T09:00:00Z', '2026-04-13T09:00:00Z',
         'warn', 'agent::daemon', 'bus_down', NULL, NULL, NULL,
         'retained failure', '{}', 1, '');",
    )
    .unwrap();
    drop(raw);
    let before = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(before.len(), 1);
    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    assert_eq!(Reader::open(&path).unwrap().daemon_logs().unwrap(), before);
    let raw = Connection::open(&path).unwrap();
    for (id, event, level) in [(2, "plan_seeded", "info"), (3, "worker_steps_unread", "warn")] {
        assert_eq!(
            raw.execute(
                "INSERT INTO daemon_logs VALUES (?1, '2026-04-13T09:00:01Z', '2026-04-13T09:00:01Z',
             ?3, 'agent::daemon', ?2, NULL, NULL, NULL, 'worker step event', '{}', 1, '');",
                rusqlite::params![id, event, level],
            )
            .unwrap(),
            1
        );
    }
    let violations: i64 = raw
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(violations, 0);
}
