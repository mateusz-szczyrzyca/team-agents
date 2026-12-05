//! Integration of the publication and commit-guard history migrations.

use agent_core::history::MaxTextBytes;
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

#[test]
fn upgrading_version_53_preserves_publication_events_and_admits_guard_events() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let previous: Vec<_> = MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| migration.version <= 53)
        .collect();
    drop(HistoryDb::open_with(&path, &previous, MaxTextBytes::default()).unwrap());
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(
        "INSERT INTO daemon_logs VALUES (1, '2026-04-13T09:00:00Z', '2026-04-13T09:00:00Z',
         'warn', 'agent::daemon', 'publish_foreign_commits', NULL, NULL, NULL,
         'retained publication refusal', '{}', 1, '');",
    )
    .unwrap();
    drop(raw);
    let before = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(before.len(), 1);

    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());

    assert_eq!(Reader::open(&path).unwrap().daemon_logs().unwrap(), before);
    let raw = Connection::open(&path).unwrap();
    assert_eq!(
        raw.execute(
            "INSERT INTO daemon_logs VALUES (2, '2026-04-13T09:00:01Z', '2026-04-13T09:00:01Z',
             'warn', 'agent::daemon', 'commit_refused_foreign_merge', NULL, NULL, NULL,
             'guard refusal', '{}', 1, '');",
            [],
        )
        .unwrap(),
        1
    );
    let violations: i64 = raw
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(violations, 0);
}
