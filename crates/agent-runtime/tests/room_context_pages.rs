//! `Reader::room_context_page` reads a turn's retained history in bounded pages: at most
//! thirty-two turn entries a page, the fifty preceding entries only on the initial page, and
//! every page small enough for one protocol frame.
#![cfg(test)]

use agent_core::history::MaxTextBytes;
use agent_core::protocol::MAX_FRAME_BYTES;
use agent_core::state::{RoomAuthor, RoomEntry, RoomId, RoomKind, State};
use agent_runtime::history::{
    DEFAULT_QUEUE, History, HistoryDb, Reader, RoomContextError, RoomContextPage, Setup, TracingReporter,
};
use std::num::NonZeroUsize;
use std::sync::Arc;

/// One mebibyte, the headroom a page payload keeps below [`MAX_FRAME_BYTES`] for its protocol
/// envelope.
const ONE_MIB: usize = 1 << 20;
/// The plain text every numbered fixture entry carries, read back verbatim.
const TEXT: &str = "plain room line";
/// The turn entry that starts the human's turn in the assembled-pages fixture.
const FIRST_TURN_ENTRY: u16 = 61;

/// Parses a room id `M-<n>`.
fn id(n: u16) -> RoomId {
    format!("M-{n}").parse().unwrap()
}

/// A room entry from the human at `M-61`, otherwise from supervisor `alpha`.
fn entry(n: u16, text: &str) -> RoomEntry {
    RoomEntry {
        id: id(n),
        at: "2026-12-29T12:00:00Z".parse().unwrap(),
        from: if n == FIRST_TURN_ENTRY {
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

/// Starts a fresh history at `path`, appends the numbered entries `M-1`..`M-count` with the
/// same text under a room keep of twenty, and closes the writer.
async fn populate(path: &std::path::Path, count: u16, text: &str) {
    let started = History::start(
        HistoryDb::open(path, MaxTextBytes::default()).unwrap(),
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::new(TracingReporter),
        },
    )
    .unwrap();
    let mut state = State::new();
    for n in 1..=count {
        started
            .history
            .append_room(&mut state, entry(n, text), NonZeroUsize::new(20).unwrap())
            .await
            .unwrap();
    }
    started.writer.close().unwrap();
}

/// Reads the whole turn from `first` through `through` one page at a time, resuming each later
/// page with the previous page's last turn entry, and returns the pages in order. `cap` bounds
/// the loop in case a page never reports its end.
fn paginate(reader: &Reader, first: &RoomId, through: &RoomId, cap: usize) -> Vec<RoomContextPage> {
    let mut after = None;
    let mut pages = Vec::new();
    loop {
        assert!(pages.len() <= cap, "pagination did not stop within {cap} pages");
        let page = reader.room_context_page(first, through, after.as_ref()).unwrap();
        let more = page.has_more();
        after = page.context().turn().last().map(|last| last.id.clone());
        pages.push(page);
        if !more {
            break;
        }
    }
    pages
}

#[tokio::test]
async fn pagination_from_m_61_through_m_350_assembles_the_whole_turn_in_bounded_pages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    populate(&path, 355, TEXT).await;
    let reader = Reader::open(&path).unwrap();
    let pages = paginate(&reader, &id(FIRST_TURN_ENTRY), &id(350), 291);
    assert!(
        pages.len() >= 10,
        "at most thirty-two turn entries a page need at least ten pages"
    );
    let mut collected: Vec<RoomEntry> = Vec::new();
    for (index, page) in pages.iter().enumerate() {
        assert!(
            page.context().turn().len() <= 32,
            "page {index} carries at most thirty-two turn entries"
        );
        if index == 0 {
            assert_eq!(
                page.context()
                    .preceding()
                    .iter()
                    .map(|e| e.id.clone())
                    .collect::<Vec<_>>(),
                (11..=60).map(id).collect::<Vec<_>>()
            );
        } else {
            assert!(
                page.context().preceding().is_empty(),
                "only the initial page carries preceding entries"
            );
        }
        collected.extend(page.context().turn().iter().cloned());
    }
    assert!(
        !pages.last().unwrap().has_more(),
        "the final page reports no further page"
    );
    assert_eq!(
        collected.iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
        (61..=350).map(id).collect::<Vec<_>>()
    );
    assert!(collected.iter().all(|e| e.text.as_str() == TEXT));
    assert_eq!(collected.first().unwrap().from, RoomAuthor::Human { login: None });
    assert!(
        collected
            .iter()
            .skip(1)
            .all(|e| e.from == RoomAuthor::Supervisor("alpha".parse().unwrap()))
    );
    assert!(
        !collected.iter().any(|e| e.id == id(351)),
        "M-351 is retained but outside the turn"
    );
}

#[tokio::test]
async fn a_later_page_carries_no_preceding_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    populate(&path, 355, TEXT).await;
    let reader = Reader::open(&path).unwrap();
    let page = reader
        .room_context_page(&id(FIRST_TURN_ENTRY), &id(350), Some(&id(92)))
        .unwrap();
    assert!(
        page.context().preceding().is_empty(),
        "only the initial page carries preceding entries"
    );
    assert_eq!(page.context().turn().first().unwrap().id, id(93));
    assert!(page.context().turn().iter().all(|e| e.id > id(92)));
    assert!(
        page.context().turn().len() <= 32,
        "a page carries at most thirty-two turn entries"
    );
}

#[tokio::test]
async fn cursor_bounds_outside_the_turn_return_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    populate(&path, 355, TEXT).await;
    let reader = Reader::open(&path).unwrap();
    for after in [id(60), id(350), id(351)] {
        assert!(
            matches!(
                reader.room_context_page(&id(FIRST_TURN_ENTRY), &id(350), Some(&after)),
                Err(RoomContextError::Unavailable { first, through }) if first == id(61) && through == id(350)
            ),
            "the cursor {after} is below the first anchor, equal to the boundary or above it"
        );
    }
}

#[tokio::test]
async fn a_missing_cursor_anchor_returns_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    populate(&path, 120, TEXT).await;
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(
        "DELETE FROM daemon_logs WHERE event = 'room_posted' AND json_extract(fields, '$.entry.id') = ?",
        [id(100).to_string()],
    )
    .unwrap();
    drop(db);
    let reader = Reader::open(&path).unwrap();
    assert!(
        matches!(
            reader.room_context_page(&id(61), &id(120), Some(&id(100))),
            Err(RoomContextError::Unavailable { first, through }) if first == id(61) && through == id(120)
        ),
        "the cursor anchor M-100 is not retained"
    );
}

#[tokio::test]
async fn a_duplicated_cursor_anchor_returns_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    populate(&path, 120, TEXT).await;
    populate(&path, 50, "second generation").await;
    let reader = Reader::open(&path).unwrap();
    assert!(
        matches!(
            reader.room_context_page(&id(61), &id(120), Some(&id(25))),
            Err(RoomContextError::Unavailable { first, through }) if first == id(61) && through == id(120)
        ),
        "the cursor anchor M-25 is ambiguous while its anchors are unique"
    );
}

#[tokio::test]
async fn worst_case_pages_stay_below_the_protocol_frame_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let text = "\u{1}".repeat(16 * 1024);
    populate(&path, 350, &text).await;
    let reader = Reader::open(&path).unwrap();
    let pages = paginate(&reader, &id(1), &id(350), 351);
    let mut collected: Vec<RoomEntry> = Vec::new();
    for page in &pages {
        let payload = serde_json::to_vec(&(page.context().preceding(), page.context().turn())).unwrap();
        assert!(
            payload.len() < MAX_FRAME_BYTES - ONE_MIB,
            "a page payload of {} bytes leaves less than a mebibyte of protocol-envelope headroom",
            payload.len()
        );
        collected.extend(page.context().turn().iter().cloned());
    }
    assert_eq!(
        collected.iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
        (1..=350).map(id).collect::<Vec<_>>()
    );
    assert!(collected.iter().all(|e| e.text.as_str().len() == 16 * 1024));
}

#[tokio::test]
async fn ambiguous_in_range_history_cursor_returns_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    // Populate M-1..M-120
    populate(&path, 120, TEXT).await;
    let reader = Reader::open(&path).unwrap();
    // With bounds M-61..M-120 and after M-100, first assert the unmodified reader returns a successful page whose first turn entry is M-101.
    let page = reader.room_context_page(&id(61), &id(120), Some(&id(100))).unwrap();
    assert_eq!(page.context().turn().first().unwrap().id, id(101));
    // Now duplicate the in-range cursor M-100 by updating M-99's entry.id to M-100
    let db = rusqlite::Connection::open(&path).unwrap();
    let changed = db.execute(
        "UPDATE daemon_logs SET fields = json_set(fields, '$.entry.id', ?) WHERE json_extract(fields, '$.entry.id') = ? AND event = 'room_posted'",
        rusqlite::params![id(100).to_string(), id(99).to_string()],
    ).unwrap();
    assert_eq!(changed, 1, "exactly one row changed");
    drop(db);
    // Open a new Reader to see the change
    let reader = Reader::open(&path).unwrap();
    // A new Reader must return the exact RoomContextError::Unavailable with first M-61 and through M-120.
    assert!(
        matches!(
            reader.room_context_page(&id(61), &id(120), Some(&id(100))),
            Err(RoomContextError::Unavailable { first, through }) if first == id(61) && through == id(120)
        ),
        "the cursor anchor M-100 is ambiguous while its anchors M-61 and M-120 are unique"
    );
}

#[tokio::test]
async fn duplicated_cursor_anchor_via_insert_returns_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    // Populate M-1..M-120
    populate(&path, 120, TEXT).await;
    let reader = Reader::open(&path).unwrap();
    // Verify normal page before duplication
    let page = reader.room_context_page(&id(61), &id(120), Some(&id(100))).unwrap();
    assert_eq!(page.context().turn().first().unwrap().id, id(101));
    // Duplicate M-100 via INSERT SELECT
    let db = rusqlite::Connection::open(&path).unwrap();
    let inserted = db.execute(
        "INSERT INTO daemon_logs (first_at, at, level, module, event, team, task, run, message, fields, count, cut) SELECT first_at, at, level, module, event, team, task, run, message, fields, count, cut FROM daemon_logs WHERE event = 'room_posted' AND json_extract(fields, '$.entry.id') = ?",
        rusqlite::params![id(100).to_string()],
    ).unwrap();
    assert_eq!(inserted, 1, "exactly one duplicate row inserted");
    drop(db);
    // New Reader should see ambiguity
    let reader = Reader::open(&path).unwrap();
    assert!(
        matches!(
            reader.room_context_page(&id(61), &id(120), Some(&id(100))),
            Err(RoomContextError::Unavailable { first, through }) if first == id(61) && through == id(120)
        ),
        "the duplicated cursor anchor M-100 via insert makes it ambiguous"
    );
}
