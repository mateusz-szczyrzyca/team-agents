//! Context comes from complete retained history rather than the state's small room cache.
use super::*;
use crate::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};
use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_core::state::{RoomAuthor, RoomKind, State};
use std::{num::NonZeroUsize, path::Path, sync::Arc};

fn id(n: u16) -> RoomId {
    format!("M-{n}").parse().unwrap()
}
fn entry(n: u16, text: &str) -> RoomEntry {
    RoomEntry {
        id: id(n),
        at: "2026-12-28T12:00:00Z".parse().unwrap(),
        from: if n == 61 {
            RoomAuthor::Human { login: None }
        } else {
            RoomAuthor::Supervisor("alpha".parse().unwrap())
        },
        kind: RoomKind::Message,
        text: text.to_owned().try_into().unwrap(),
        to: None,
        reply_to: None,
    }
}
async fn populate(path: &Path, count: u16) -> State {
    let started = History::start_with_secrets(
        HistoryDb::open(path, MaxTextBytes::default()).unwrap(),
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::new(TracingReporter),
        },
        Secrets::parse("github_token = 'example-private-token'", 0o600).unwrap(),
    )
    .unwrap();
    let mut state = State::new();
    for n in 1..=count {
        started
            .history
            .append_room(
                &mut state,
                entry(n, "Zażółć **bold** example-private-token"),
                NonZeroUsize::new(20).unwrap(),
            )
            .await
            .unwrap();
    }
    started.writer.close().unwrap();
    state
}
#[tokio::test]
async fn room_context_pages_all_turn_entries_with_fifty_preceding_despite_room_keep_twenty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let state = populate(&path, 230).await;
    assert_eq!(state.room().len(), 20);
    assert!(state.room().iter().all(|e| e.id > id(61)));
    let context = Reader::open(&path).unwrap().room_context(&id(61), &id(229)).unwrap();
    assert_eq!(
        context.preceding().iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
        (11..=60).map(id).collect::<Vec<_>>()
    );
    assert_eq!(
        context.turn().iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
        (61..=229).map(id).collect::<Vec<_>>()
    );
    assert_eq!(context.turn().first().unwrap().from, RoomAuthor::Human { login: None });
    assert!(
        context
            .preceding()
            .iter()
            .chain(context.turn())
            .all(|e| e.text.as_str() == "Zażółć **bold** ***")
    );
}
#[tokio::test]
async fn room_context_returns_fewer_preceding_entries_at_the_start_of_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    populate(&path, 3).await;
    let context = Reader::open(&path).unwrap().room_context(&id(2), &id(3)).unwrap();
    assert_eq!(context.preceding(), &[entry(1, "Zażółć **bold** ***")]);
    assert_eq!(
        context.turn(),
        &[entry(2, "Zażółć **bold** ***"), entry(3, "Zażółć **bold** ***")]
    );
}
#[tokio::test]
async fn room_context_reports_unavailable_when_any_required_entry_is_not_retained() {
    let dir = tempfile::tempdir().unwrap();
    for removed in [61, 70, 90] {
        let path = dir.path().join(format!("missing-{removed}.db"));
        populate(&path, 90).await;
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute(
            "DELETE FROM daemon_logs WHERE event = 'room_posted' AND json_extract(fields, '$.entry.id') = ?",
            [id(removed).to_string()],
        )
        .unwrap();
        drop(db);
        assert!(
            matches!(Reader::open(&path).unwrap().room_context(&id(61), &id(90)), Err(RoomContextError::Unavailable { first, through }) if first == id(61) && through == id(90))
        );
    }
}
#[tokio::test]
async fn room_context_reports_unavailable_for_empty_history_or_reversed_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    populate(&path, 0).await;
    let reader = Reader::open(&path).unwrap();
    assert!(matches!(
        reader.room_context(&id(1), &id(1)),
        Err(RoomContextError::Unavailable { .. })
    ));
    assert!(matches!(
        reader.room_context(&id(2), &id(1)),
        Err(RoomContextError::Unavailable { .. })
    ));
}
#[tokio::test]
async fn room_context_rejects_malformed_persisted_entries_instead_of_skipping_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    populate(&path, 2).await;
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("UPDATE daemon_logs SET fields = json_set(fields, '$.entry.from', 'unknown') WHERE event = 'room_posted' AND json_extract(fields, '$.entry.id') = 'M-2'", []).unwrap();
    drop(db);
    assert!(matches!(
        Reader::open(&path).unwrap().room_context(&id(1), &id(2)),
        Err(RoomContextError::Read(_))
    ));
}
#[tokio::test]
async fn room_context_reports_retention_loss_even_while_the_state_has_the_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let state = populate(&path, 3).await;
    HistoryDb::open(&path, MaxTextBytes::default())
        .unwrap()
        .retain(&crate::history::Retention {
            closed_before: None,
            logs_before: Some("2026-12-29T00:00:00Z".parse().unwrap()),
            home: dir.path().to_owned(),
        })
        .unwrap();
    assert_eq!(state.room().len(), 3);
    assert!(matches!(
        Reader::open(&path).unwrap().room_context(&id(1), &id(3)),
        Err(RoomContextError::Unavailable { .. })
    ));
}
