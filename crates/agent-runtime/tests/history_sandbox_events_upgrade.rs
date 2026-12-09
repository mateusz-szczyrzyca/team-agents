//! Schema 66 histories retain logs, links, search rows and cursors when `sandbox_applied` and `sandbox_unavailable`
//! are admitted.

use agent_core::history::MaxTextBytes;
use agent_core::log::{LogEvent, LogLevel};
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

#[test]
fn upgrading_version_66_preserves_logs_links_search_and_cursor_and_admits_sandbox_events() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("fixtures/history-before-sandbox-events.sql"))
        .unwrap();
    let version_before: u32 = raw.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
    assert_eq!(version_before, 66);
    raw.execute_batch(
        "INSERT INTO history_cursors (name, value) VALUES ('daemon_logs', 10);
         INSERT INTO daemon_logs VALUES (7, '2026-12-09T01:00:00Z', '2026-12-09T01:00:00Z',
         'warn', 'agent::daemon', 'bus_down', 'team-20261209-010000-abcd', NULL, NULL, 'retained failure', '{}', 1, '');
         INSERT INTO daemon_log_rounds VALUES (7, 1, 'round-20261209-010000-abcd');",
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
    assert!(version_after >= 67);

    let links: (i64, i64, String) = raw
        .query_row("SELECT * FROM daemon_log_rounds", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    assert_eq!(links, (7, 1, "round-20261209-010000-abcd".to_owned()));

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
            "INSERT INTO daemon_logs VALUES (11, '2026-12-09T02:00:00Z', '2026-12-09T02:00:00Z',
             'info', 'agent_runtime::run::launch::sandbox', 'sandbox_applied', NULL, 'task-20261209-010000-abcd', 'run-20261209-010000-abcd',
             'sandbox applied', '{\"mode\":\"writes\",\"status\":\"sandbox: writes (files)\"}', 1, '')",
            [],
        )
        .unwrap(),
        1
    );
    assert_eq!(
        raw.execute(
            "INSERT INTO daemon_logs VALUES (12, '2026-12-09T02:00:01Z', '2026-12-09T02:00:01Z',
             'error', 'agent_runtime::run::launch::sandbox', 'sandbox_unavailable', NULL, 'task-20261209-010000-abcd', 'run-20261209-010000-abcd',
             'sandbox unavailable: refusing to start run', '{\"mode\":\"writes\",\"error\":\"no landlock\"}', 1, '')",
            [],
        )
        .unwrap(),
        1
    );

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(logs.len(), 3);
    assert_eq!(logs[0], before[0]);
    assert_eq!(logs[1].event(), LogEvent::SandboxApplied);
    assert_eq!(logs[1].level(), LogLevel::Info);
    assert_eq!(logs[2].event(), LogEvent::SandboxUnavailable);
    assert_eq!(logs[2].level(), LogLevel::Error);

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
