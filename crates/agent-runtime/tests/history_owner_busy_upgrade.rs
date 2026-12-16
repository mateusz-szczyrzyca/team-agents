//! Owner-busy event migration retains historical logs, links, search and cursors, and admits the warn event only.

use agent_core::history::MaxTextBytes;
use agent_core::log::LogLevel;
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

#[test]
fn owner_busy_event_upgrade_preserves_old_logs_links_search_and_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("fixtures/history-before-owner-busy.sql"))
        .unwrap();
    let version_before: u32 = raw.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
    assert_eq!(version_before, 81);
    raw.execute_batch(
        "INSERT INTO history_cursors (name, value) VALUES ('daemon_logs', 10);
         INSERT INTO daemon_logs VALUES (7, '2026-12-15T01:00:00Z', '2026-12-15T01:00:00Z',
         'error', 'agent::daemon::owner', 'cli_settings_changed', 'team-20261215-010000-abcd', 'task-20261215-010000-abcd', NULL, 'retained settings', '{}', 1, '');
         INSERT INTO daemon_log_rounds VALUES (7, 1, 'round-20261215-010000-abcd');",
    )
    .unwrap();
    drop(raw);

    let before = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(before.len(), 1);

    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    assert_eq!(Reader::open(&path).unwrap().daemon_logs().unwrap(), before);

    let raw = Connection::open(&path).unwrap();
    let version_after: u32 = raw.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
    assert_eq!(version_after, MIGRATIONS.last().unwrap().version);
    assert!(version_after >= 82);

    let links: (i64, i64, String) = raw
        .query_row("SELECT * FROM daemon_log_rounds", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    assert_eq!(links, (7, 1, "round-20261215-010000-abcd".to_owned()));

    let search: (i64, i64, String) = raw
        .query_row(
            "SELECT rowid, log, body FROM history_search WHERE history_search MATCH 'retained'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(search, (-7, 7, "retained settings".to_owned()));

    let cursor: i64 = raw
        .query_row(
            "SELECT value FROM history_cursors WHERE name = 'daemon_logs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursor, 10);

    let inserted = raw.execute(
        "INSERT INTO daemon_logs VALUES (11, '2026-12-15T02:00:00Z', '2026-12-15T02:00:00Z',
         'warn', 'agent::daemon::owner', 'owner_busy', 'team-20261215-010000-abcd', 'task-20261215-010000-abcd', NULL, 'owner busy',
         '{\"step\":\"tick\",\"seconds\":\"11\"}', 1, '')",
        [],
    );
    assert!(matches!(inserted, Ok(1)), "{inserted:?}");

    let refused = raw.execute(
        "INSERT INTO daemon_logs VALUES (12, '2026-12-15T03:00:00Z', '2026-12-15T03:00:00Z',
         'info', 'agent::daemon::owner', 'owner_busy', 'team-20261215-010000-abcd', 'task-20261215-010000-abcd', NULL, 'owner busy',
         '{}', 1, '')",
        [],
    );
    assert!(
        matches!(&refused, Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::ConstraintViolation),
        "an info owner_busy row must be refused by the CHECK: {refused:?}"
    );

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0], before[0]);
    assert_eq!(logs[1].event().as_str(), "owner_busy");
    assert_eq!(logs[1].level(), LogLevel::Warn);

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
