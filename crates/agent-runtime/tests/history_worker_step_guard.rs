//! Migration of pre-worker-guard histories without losing their existing log rows.

use agent_core::history::MaxTextBytes;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

#[test]
fn history_worker_step_guard_preserves_version_58_and_accepts_new_event() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("fixtures/history-before-worker-step-guard.sql"))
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
        'warn', 'agent::daemon', 'commit_refused_worker_step', NULL, NULL, NULL, 'returned', '{}', 1, '');",
        [],
    );
    assert!(
        matches!(inserted, Ok(1)),
        "worker-file refusal event must be accepted: {inserted:?}"
    );
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0], before[0]);
    assert_eq!(logs[1].event().as_str(), "commit_refused_worker_step");
    let violations: i64 = raw
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(violations, 0);
}
