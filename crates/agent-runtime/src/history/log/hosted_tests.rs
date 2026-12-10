//! The hosted bus event survives the history schema constraints.
#[test]
fn host_failure_is_a_persistable_error_event() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    drop(crate::history::HistoryDb::open(&path, agent_core::history::MaxTextBytes::default()).unwrap());
    let connection = rusqlite::Connection::open(path).unwrap();
    connection.execute(
        "INSERT INTO daemon_logs(first_at,at,level,module,event,message,fields,count,cut) VALUES(?1,?1,'error','daemon','bus_host_failed','bus unavailable','{}',1,'complete')",
        ["2026-12-10T00:00:00Z"],
    ).unwrap();
}
