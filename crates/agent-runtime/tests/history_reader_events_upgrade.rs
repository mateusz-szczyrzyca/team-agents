//! Reader warning migrations preserve existing logs, links, search and cursors.

use agent_core::history::MaxTextBytes;
use agent_core::log::{LogEvent, LogLevel};
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

#[test]
fn reader_events_upgrade_preserves_old_logs_links_search_and_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("fixtures/history-before-reader-events.sql"))
        .unwrap();
    let version_before: u32 = raw.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
    assert_eq!(version_before, 99);
    raw.execute_batch(
        "INSERT INTO history_cursors (name, value) VALUES ('daemon_logs', 10);
         INSERT INTO daemon_logs VALUES (7, '2026-12-25T01:00:00Z', '2026-12-25T01:00:00Z',
         'info', 'agent::daemon::gate', 'gate_finished', 'team-20261225-010000-abcd', 'task-20261225-010000-abcd', NULL, 'retained gate', '{}', 1, '');
         INSERT INTO daemon_log_rounds VALUES (7, 1, 'round-20261225-010000-abcd');",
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
    assert!(version_after >= 100);

    let links: (i64, i64, String) = raw
        .query_row("SELECT * FROM daemon_log_rounds", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    assert_eq!(links, (7, 1, "round-20261225-010000-abcd".to_owned()));

    let search: (i64, i64, String) = raw
        .query_row(
            "SELECT rowid, log, body FROM history_search WHERE history_search MATCH 'retained'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(search, (-7, 7, "retained gate".to_owned()));

    let cursor: i64 = raw
        .query_row(
            "SELECT value FROM history_cursors WHERE name = 'daemon_logs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursor, 10);

    for (id, event) in [
        (11, LogEvent::StrictReaderSkipped),
        (12, LogEvent::ReaderProgramMissing),
    ] {
        let inserted = raw.execute(
            "INSERT INTO daemon_logs VALUES (?1, '2026-12-25T02:00:00Z', '2026-12-25T02:00:00Z',
             'warn', 'agent_runtime::run', ?2, 'team-20261225-010000-abcd', 'task-20261225-010000-abcd',
             NULL, 'reader warning', '{\"reason\":\"test\"}', 1, '')",
            rusqlite::params![id, event.as_str()],
        );
        assert!(matches!(inserted, Ok(1)), "{inserted:?}");
    }

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(logs.len(), 3);
    assert_eq!(logs[0], before[0]);
    assert_eq!(logs[1].event(), LogEvent::StrictReaderSkipped);
    assert_eq!(logs[1].level(), LogLevel::Warn);
    assert_eq!(logs[2].event(), LogEvent::ReaderProgramMissing);
    assert_eq!(logs[2].level(), LogLevel::Warn);

    let cursor: i64 = raw
        .query_row(
            "SELECT value FROM history_cursors WHERE name = 'daemon_logs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursor, 12);

    let violations: i64 = raw
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(violations, 0);
}
