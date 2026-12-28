//! The real global-room append cause in the exhaustive daemon log catalog.
use super::*;

pub(super) async fn record_room_posted(observed: &mut BTreeSet<LogEvent>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let mut state = agent_core::state::State::new();
    let entry = agent_core::state::RoomEntry {
        id: "M-1".parse().unwrap(),
        at: "2026-12-28T12:00:00Z".parse().unwrap(),
        from: agent_core::state::RoomAuthor::Daemon,
        kind: agent_core::state::RoomKind::Action,
        text: "supervisor alpha requested status".to_owned().try_into().unwrap(),
        to: None,
        reply_to: None,
    };
    started
        .history
        .append_room(&mut state, entry.clone(), std::num::NonZeroUsize::new(200).unwrap())
        .await
        .unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.event(), LogEvent::RoomPosted);
    assert_eq!(row.level(), LogLevel::Info);
    assert!(row.team().is_none() && row.task().is_none() && row.run().is_none());
    assert_eq!(row.fields().get("entry"), Some(&json!(entry)));
    assert_eq!(state.room(), [entry]);
    observed.insert(row.event());
    started.writer.close().unwrap();
}
