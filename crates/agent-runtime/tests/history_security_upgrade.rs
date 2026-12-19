//! Histories from before the security check retain their records and admit its started event.

use agent_core::history::MaxTextBytes;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

#[test]
fn security_check_started_upgrade_preserves_old_logs_links_search_and_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("fixtures/history-before-security.sql"))
        .unwrap();
    raw.execute_batch(
        "INSERT INTO history_cursors (name, value) VALUES ('daemon_logs', 10);
         INSERT INTO daemon_logs VALUES (7, '2026-12-11T01:00:00Z', '2026-12-11T01:00:00Z',
         'warn', 'agent::daemon', 'bus_down', 'team-20261211-010000-abcd', NULL, NULL, 'retained failure', '{}', 1, '');
         INSERT INTO daemon_log_rounds VALUES (7, 1, 'round-20261211-010000-abcd');",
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
    assert_eq!(links, (7, 1, "round-20261211-010000-abcd".to_owned()));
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
    let inserted = raw.execute(
        "INSERT INTO daemon_logs VALUES (11, '2026-12-19T02:00:00Z', '2026-12-19T02:00:00Z',
         'info', 'agent::daemon::owner', 'security_check_started', 'team-20261211-010000-abcd', 'task-20261211-010000-abcd',
         'run-20261211-010000-abcd', 'a security check starts for an approved pull request',
         '{\"pr\":\"268\",\"tip\":\"abc1234\"}', 1, '')",
        [],
    );
    assert!(matches!(inserted, Ok(1)), "{inserted:?}");
    let violations: i64 = raw
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(violations, 0);
}

#[test]
fn security_check_skipped_upgrade_admits_the_skipped_event() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("fixtures/history-before-security.sql"))
        .unwrap();
    drop(raw);
    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    let raw = Connection::open(&path).unwrap();
    let inserted = raw.execute(
        "INSERT INTO daemon_logs VALUES (12, '2026-12-19T03:00:00Z', '2026-12-19T03:00:00Z',
         'info', 'agent::daemon::owner', 'security_check_skipped', 'team-20261211-010000-abcd', NULL,
         NULL, 'a security check is skipped for an approved pull request',
         '{\"pr\":\"268\",\"tip\":\"abc1234\"}', 1, '')",
        [],
    );
    assert!(matches!(inserted, Ok(1)), "{inserted:?}");
}
