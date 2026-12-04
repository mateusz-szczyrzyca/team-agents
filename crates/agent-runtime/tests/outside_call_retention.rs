//! Exclusive retention cutoff for outside calls.
use agent_core::history::MaxTextBytes;
use agent_runtime::history::HistoryDb;

#[test]
fn calls_older_than_keep_days_are_removed() {
    use agent_runtime::history::{History, Setup, TracingReporter};
    use std::{num::NonZeroUsize, sync::Arc};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let raw = rusqlite::Connection::open(&path).unwrap();
    let exists: bool = raw
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='outside_calls')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(exists, "outside_calls exists before retention");
    for day in [15, 16, 29] {
        raw.execute("INSERT INTO outside_calls(at,tool,operation,args,duration_ms,outcome,stdout,stdout_bytes,stderr,stderr_bytes) VALUES(?1,'git','test','[]',0,'ok','',0,'',0)",[format!("2026-11-{day}T12:00:00Z")]).unwrap();
    }
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: NonZeroUsize::new(256).unwrap(),
        },
    )
    .unwrap();
    started.history.retain_calls("2026-11-16T12:00:00Z".parse().unwrap());
    started.history.flush();
    let rows: Vec<String> = raw
        .prepare("SELECT at FROM outside_calls ORDER BY at")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows, ["2026-11-16T12:00:00Z", "2026-11-29T12:00:00Z"]);
    started.writer.close().unwrap();
}
