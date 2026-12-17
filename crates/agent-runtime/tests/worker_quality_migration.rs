//! Compatibility of the pool-worker judgement log-event migration.

use agent_core::history::MaxTextBytes;
use agent_runtime::history::HistoryDb;
use agent_runtime::history::schema::MIGRATIONS;
use rusqlite::Connection;

/// Complete persisted log rows, independent of the database connection.
fn logs(raw: &Connection) -> Vec<String> {
    raw.prepare("SELECT json_array(id,first_at,at,level,module,event,team,task,run,message,fields,count,cut) FROM daemon_logs ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn worker_quality_migration_preserves_history_and_accepts_new_events() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let old: Vec<_> = MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= 85)
        .copied()
        .collect();
    drop(HistoryDb::open_with(&path, &old, MaxTextBytes::default()).unwrap());
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(
        r#"INSERT INTO daemon_logs(id,first_at,at,level,module,event,message,fields,count,cut)
           VALUES(7,'2026-12-17T07:00:00Z','2026-12-17T07:00:00Z','info','agent::daemon::owner',
                  'worker_request_ended','kept evidence','{"worker":"żółć","request":"H1","outcome":"brought"}',1,'{}');
           INSERT INTO daemon_log_rounds(log,position,round) VALUES(7,1,'round-kept');
           UPDATE history_cursors SET value=500 WHERE name='daemon_logs';"#,
    )
    .unwrap();
    let before = logs(&raw);
    drop(raw);

    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());

    let raw = Connection::open(&path).unwrap();
    assert_eq!(logs(&raw), before);
    let links: Vec<(i64, i64, String)> = raw
        .prepare("SELECT log,position,round FROM daemon_log_rounds")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(links, vec![(7, 1, "round-kept".to_owned())]);
    assert_eq!(
        raw.query_row(
            "SELECT value FROM history_cursors WHERE name='daemon_logs'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        500
    );
    let search: Vec<(i64, i64, String)> = raw
        .prepare("SELECT rowid,log,body FROM history_search WHERE history_search MATCH 'evidence'")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(search, vec![(-7, 7, "kept evidence".to_owned())]);

    for event in ["worker_deprioritised", "worker_restored"] {
        let inserted = raw.execute(
            "INSERT INTO daemon_logs(first_at,at,level,module,event,message,fields,count,cut) VALUES('2026-12-17T08:00:00Z','2026-12-17T08:00:00Z','info','agent::daemon::owner',?1,'quality evidence','{}',1,'{}')",
            [event],
        );
        assert!(matches!(inserted, Ok(1)), "{event}: {inserted:?}");
    }
    raw.execute(
        "UPDATE daemon_logs SET message='updated evidence' WHERE event='worker_restored'",
        [],
    )
    .unwrap();
    assert_eq!(
        raw.query_row(
            "SELECT count(*) FROM history_search WHERE history_search MATCH 'updated'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    raw.execute("DELETE FROM daemon_logs WHERE event='worker_restored'", [])
        .unwrap();
    assert_eq!(
        raw.query_row(
            "SELECT count(*) FROM history_search WHERE history_search MATCH 'updated'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}
