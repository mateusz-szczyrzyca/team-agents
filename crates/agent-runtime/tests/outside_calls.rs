//! Outside-call migration compatibility and independent recording.
use agent_core::history::MaxTextBytes;
use agent_runtime::history::{HistoryDb, schema::MIGRATIONS};

#[test]
fn migration_052_on_an_old_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let old: Vec<_> = MIGRATIONS.iter().filter(|m| m.version <= 50).copied().collect();
    drop(HistoryDb::open_with(&path, &old, MaxTextBytes::default()).unwrap());
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch("CREATE TABLE retained_marker(value TEXT); INSERT INTO retained_marker VALUES('old row');")
        .unwrap();
    drop(raw);
    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    let raw = rusqlite::Connection::open(&path).unwrap();
    let version: u32 = raw.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, MIGRATIONS.last().unwrap().version);
    assert_eq!(
        raw.query_row("SELECT count(*) FROM outside_calls", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        raw.query_row("SELECT value FROM retained_marker", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "old row"
    );
}
