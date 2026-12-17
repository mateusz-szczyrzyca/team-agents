//! Histories from before recovery wakes retain their logs and accept the new warning after upgrade.

use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

use super::support::roomy;

#[test]
fn version_86_history_keeps_logs_links_search_and_cursor_and_accepts_round_nothing_woken() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("../fixtures/history-v86-before-round-nothing-woken.sql"))
        .unwrap();
    drop(raw);
    let before = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(before.len(), 1);

    drop(HistoryDb::open(&path, roomy()).unwrap());

    assert_eq!(Reader::open(&path).unwrap().daemon_logs().unwrap(), before);
    let raw = Connection::open(&path).unwrap();
    let link: (i64, i64, String) = raw
        .query_row("SELECT log, position, round FROM daemon_log_rounds", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    assert_eq!(link, (7, 1, "round-20261119-090000-idle".to_owned()));
    let search: Vec<i64> = raw
        .prepare("SELECT log FROM history_search WHERE history_search MATCH 'retained'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(search, [7]);
    let cursor: i64 = raw
        .query_row(
            "SELECT value FROM history_cursors WHERE name = 'daemon_logs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursor, 7);
    let inserted = raw.execute(
        "INSERT INTO daemon_logs VALUES (8, '2026-12-17T09:05:00Z', '2026-12-17T09:05:00Z', 'warn', \
         'agent::daemon::owner', 'round_nothing_woken', NULL, NULL, NULL, 'round woken', '{\"count\":1}', 1, '');",
        [],
    );
    assert!(
        matches!(inserted, Ok(1)),
        "the upgraded history must accept a recovery wake: {inserted:?}"
    );
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].event(), agent_core::log::LogEvent::RoundNothingWoken);
}
