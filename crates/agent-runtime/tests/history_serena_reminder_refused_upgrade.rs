//! Schema 64 histories retain logs, links, search rows and cursors when `serena_reminder_refused` is admitted.

use agent_core::history::MaxTextBytes;
use agent_core::log::LogEvent;
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

#[test]
fn upgrading_version_64_preserves_logs_links_search_and_cursor_and_admits_serena_reminder_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let previous: Vec<_> = MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| migration.version <= 64)
        .collect();
    drop(HistoryDb::open_with(&path, &previous, MaxTextBytes::default()).unwrap());
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(
        "INSERT INTO daemon_logs VALUES (7, '2026-12-08T01:00:00Z', '2026-12-08T01:00:00Z',
         'warn', 'agent::daemon', 'bus_down', 'team-20261208-010000-abcd', NULL, NULL, 'retained failure', '{}', 1, '');
         INSERT INTO daemon_log_rounds VALUES (7, 1, 'round-20261208-010000-abcd');
         UPDATE history_cursors SET value = 10 WHERE name = 'daemon_logs';",
    )
    .unwrap();
    drop(raw);
    let before = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(before.len(), 1);
    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    assert_eq!(Reader::open(&path).unwrap().daemon_logs().unwrap(), before);
    let raw = Connection::open(&path).unwrap();
    let links: (i64, i64, String) = raw
        .query_row("SELECT * FROM daemon_log_rounds", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    assert_eq!(links, (7, 1, "round-20261208-010000-abcd".to_owned()));
    let search: (i64, i64, String) = raw
        .query_row(
            "SELECT rowid, log, body FROM history_search WHERE history_search MATCH 'retained'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(search, (-7, 7, "retained failure".to_owned()));
    let cursor: i64 = raw
        .query_row(
            "SELECT value FROM history_cursors WHERE name = 'daemon_logs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursor, 10);
    assert_eq!(
        raw.execute(
            "INSERT INTO daemon_logs VALUES (11, '2026-12-08T02:00:00Z', '2026-12-08T02:00:00Z',
             'warn', 'agent::daemon', 'serena_reminder_refused', NULL, 'task-20261208-010000-abcd', 'run-20261208-010000-abcd',
             'the bus refused the reminder of Serena; it is not tried again', '{\"error\":\"not found\"}', 1, '')",
            [],
        )
        .unwrap(),
        1
    );
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0], before[0]);
    assert_eq!(logs[1].event(), LogEvent::SerenaReminderRefused);
    let cursor: i64 = raw
        .query_row(
            "SELECT value FROM history_cursors WHERE name = 'daemon_logs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursor, 11);
    let violations: i64 = raw
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(violations, 0);
}
