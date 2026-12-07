//! Migration of pre-hand-back histories without losing their existing log rows.

use agent_core::history::MaxTextBytes;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

#[test]
fn history_worker_step_hand_back_preserves_version_57_and_accepts_new_event() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("fixtures/history-before-worker-step-hand-back.sql"))
        .unwrap();
    raw.execute_batch(
        "INSERT INTO daemon_logs VALUES (1, '2026-04-13T09:00:00Z', '2026-04-13T09:00:00Z',
        'info', 'agent::daemon', 'worker_step_waiting', NULL, NULL, NULL, 'waiting', '{}', 1, '');",
    )
    .unwrap();
    drop(raw);
    let before = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(before.len(), 1);
    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    assert_eq!(Reader::open(&path).unwrap().daemon_logs().unwrap(), before);
    let raw = Connection::open(&path).unwrap();
    let inserted = raw.execute(
        "INSERT INTO daemon_logs VALUES (2, '2026-04-13T09:00:01Z', '2026-04-13T09:00:01Z',
        'info', 'agent::daemon', 'worker_step_handed_back', NULL, NULL, NULL, 'returned', '{}', 1, '');",
        [],
    );
    assert!(
        matches!(inserted, Ok(1)),
        "hand-back event must be accepted: {inserted:?}"
    );
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0], before[0]);
    assert_eq!(logs[1].event().as_str(), "worker_step_handed_back");
    let violations: i64 = raw
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(violations, 0);
}
