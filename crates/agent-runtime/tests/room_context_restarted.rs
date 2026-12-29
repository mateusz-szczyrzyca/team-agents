//! `Reader::room_context` rejects ambiguous anchors after the daemon loses its room state
//! and room identifiers restart from M-1.
#![cfg(test)]

use agent_core::history::MaxTextBytes;
use agent_core::state::{RoomAuthor, RoomEntry, RoomId, RoomKind, State};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Reader, RoomContextError, Setup, TracingReporter};
use std::num::NonZeroUsize;
use std::sync::Arc;

/// Parses a room id `M-<n>`.
fn id(n: u16) -> RoomId {
    format!("M-{n}").parse().unwrap()
}

/// A room entry with a supervisor author, no target, no reply.
fn entry(id: RoomId, text: &str) -> RoomEntry {
    RoomEntry {
        id,
        at: "2026-12-29T12:00:00Z".parse().unwrap(),
        from: RoomAuthor::Supervisor("alpha".parse().unwrap()),
        kind: RoomKind::Message,
        text: text.to_owned().try_into().unwrap(),
        to: None,
        reply_to: None,
    }
}

/// Starts the history, writes the given entries with a fresh state, and closes the writer.
async fn populate(path: &std::path::Path, entries: &[(RoomId, &str)]) {
    let started = History::start(
        HistoryDb::open(path, MaxTextBytes::default()).unwrap(),
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::new(TracingReporter),
        },
    )
    .unwrap();
    let mut state = State::new();
    for (eid, text) in entries {
        started
            .history
            .append_room(&mut state, entry(eid.clone(), text), NonZeroUsize::new(20).unwrap())
            .await
            .unwrap();
    }
    started.writer.close().unwrap();
}

#[tokio::test]
async fn ambiguous_anchors_after_state_loss_return_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");

    // First generation: M-1..M-3 with old texts.
    populate(&path, &[(id(1), "old-1"), (id(2), "old-2"), (id(3), "old-3")]).await;

    // Second generation: M-1..M-2 with new texts, simulating state loss.
    populate(&path, &[(id(1), "new-1"), (id(2), "new-2")]).await;

    let reader = Reader::open(&path).unwrap();

    // Both anchors are ambiguous: M-1 and M-2 appear twice each.
    assert!(matches!(
        reader.room_context(&id(1), &id(2)),
        Err(RoomContextError::Unavailable { first, through })
            if first == id(1) && through == id(2)
    ));

    // Mixed generations: M-2 is ambiguous (old-2 and new-2), M-3 only exists once as old-3.
    assert!(matches!(
        reader.room_context(&id(2), &id(3)),
        Err(RoomContextError::Unavailable { first, through })
            if first == id(2) && through == id(3)
    ));

    // Unique anchor: M-3 exists only once as old-3.
    let context = reader.room_context(&id(3), &id(3)).unwrap();
    assert_eq!(context.turn().len(), 1);
    assert_eq!(context.turn()[0].id, id(3));
    assert_eq!(context.turn()[0].text.as_str(), "old-3");
}

#[tokio::test]
async fn duplicate_first_anchor_only_returns_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");

    // First generation: M-1..M-3.
    populate(&path, &[(id(1), "old-1"), (id(2), "old-2"), (id(3), "old-3")]).await;

    // Second generation: only M-1 is duplicated.
    populate(&path, &[(id(1), "new-1")]).await;

    let reader = Reader::open(&path).unwrap();

    // M-1 is duplicated, M-3 is unique — but the first anchor is ambiguous.
    assert!(matches!(
        reader.room_context(&id(1), &id(3)),
        Err(RoomContextError::Unavailable { first, through })
            if first == id(1) && through == id(3)
    ));
}

#[tokio::test]
async fn duplicate_through_anchor_only_returns_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");

    // First generation: M-1, M-2.
    populate(&path, &[(id(1), "old-1"), (id(2), "old-2")]).await;

    // Second generation: M-1..M-2.  Now M-2 is duplicated, M-1 is duplicated too
    // but the key case is through=M-2 duplicated — even if first=M-1 is also duplicated,
    // both anchors are ambiguous.
    populate(&path, &[(id(1), "new-1"), (id(2), "new-2")]).await;

    let reader = Reader::open(&path).unwrap();

    // Both anchors duplicated.
    assert!(matches!(
        reader.room_context(&id(1), &id(2)),
        Err(RoomContextError::Unavailable { first, through })
            if first == id(1) && through == id(2)
    ));
}

#[tokio::test]
async fn unique_first_with_duplicate_through_anchor_returns_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");

    // First generation: M-1 old-1 and M-2 old-2.
    populate(&path, &[(id(1), "old-1"), (id(2), "old-2")]).await;

    // Second generation: only M-2 new-2 in a fresh state.
    populate(&path, &[(id(2), "new-2")]).await;

    let reader = Reader::open(&path).unwrap();

    // M-1 is unique, M-2 is duplicated — the through anchor is ambiguous.
    assert!(matches!(
        reader.room_context(&id(1), &id(2)),
        Err(RoomContextError::Unavailable { first, through })
            if first == id(1) && through == id(2)
    ));

    // M-1 is unique and can be used as both anchors.
    let context = reader.room_context(&id(1), &id(1)).unwrap();
    assert_eq!(context.turn().len(), 1);
    assert_eq!(context.turn()[0].id, id(1));
    assert_eq!(context.turn()[0].text.as_str(), "old-1");
}
