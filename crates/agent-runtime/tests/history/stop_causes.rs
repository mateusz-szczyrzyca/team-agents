//! Stop causes preserve the meaning of stopped runs across schema upgrades.

use agent_core::state::RunEnd;
use agent_runtime::history::{HistoryDb, Reader};

use super::support::roomy;

#[test]
fn version_65_stops_upgrade_to_66_without_inventing_a_cause() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(include_str!("../fixtures/history-before-stop-causes.sql"))
        .unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 65);
    drop(connection);
    let run = "run-20261117-120000-a1b2".parse().unwrap();
    let before = Reader::open(&path).unwrap().run(&run).unwrap().unwrap();
    assert_eq!(before.end.as_ref().unwrap().value.end, RunEnd::Stopped);
    assert_eq!(before.stop_cause, None);

    drop(HistoryDb::open(&path, roomy()).unwrap());

    let connection = rusqlite::Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 66);
    let after = Reader::open(&path).unwrap().run(&run).unwrap().unwrap();
    assert_eq!(after, before);
}
