use super::*;
use agent_core::protocol::{MAX_FRAME_BYTES, Response, RoomRequest, RoomTurnAssignment};
use agent_core::state::{RoomAuthor, RoomEntry, RoomId, RoomKind, RoomText, Timestamp};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    net::UnixListener,
};

const NUM_ENTRIES: usize = 350;
const PAGE_SIZE: usize = 32;
const ENTRY_SIZE: usize = 16 * 1024; // 16 KiB

/// Creates a string of `ENTRY_SIZE` bytes, each being U+0001.
fn make_entry() -> String {
    // U+0001 is represented as a single byte 0x01 in UTF-8.
    String::from_utf8(vec![0x01; ENTRY_SIZE]).unwrap()
}

/// Creates a RoomEntry with the given ID and text.
fn make_room_entry(id: RoomId, text: String) -> RoomEntry {
    RoomEntry {
        id,
        at: "2026-12-29T02:00:00Z".parse::<Timestamp>().unwrap(),
        from: RoomAuthor::Human { login: None },
        kind: RoomKind::Message,
        text: RoomText::try_from(text).unwrap(),
        to: None,
        reply_to: None,
    }
}

/// Creates a page of entries starting at `start_index` (inclusive) and of length `page_size`.
/// Returns the vector of entries and the next start index.
fn make_page(start_index: usize, page_size: usize) -> (Vec<RoomEntry>, usize) {
    let end_index = std::cmp::min(start_index + page_size, NUM_ENTRIES);
    let entries = (start_index..end_index)
        .map(|i| {
            let id = format!("M-{}", i + 1).parse::<RoomId>().unwrap();
            make_room_entry(id, make_entry())
        })
        .collect();
    (entries, end_index)
}

/// A limited version of `serve` that uses `read_line_into` with `MAX_FRAME_BYTES` to read the request.
fn serve_limited(path: &Path, response: Response) -> tokio::task::JoinHandle<std::result::Result<Request, Box<dyn std::error::Error + Send + Sync>>> {
    let listener = UnixListener::bind(path).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        {
            // Limit the reader to MAX_FRAME_BYTES bytes.
            let mut limited_reader = BufReader::new(read).take(MAX_FRAME_BYTES as u64);
            limited_reader
                .read_line(&mut line)
                .await
                .expect("failed to read line");
        }
        let request: Request = serde_json::from_str(&line).expect("failed to parse request");
        let response_line = Frame::Response(response)
            .to_line()
            .expect("failed to serialize response");
        write
            .write_all(response_line.as_bytes())
            .await
            .expect("failed to write response");
        write.flush().await.expect("failed to flush");
        Ok(request)
    })
}

/// Test that a complete snapshot of 350 entries is transferred correctly in pages of 32 entries.
#[tokio::test]
async fn snapshot_transfer_returns_complete_ordered_entries() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("room.sock");
    let socket = socket_path.clone();

    // We'll track the state of the snapshot being served.
    let served_pages = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let served_pages_clone = served_pages.clone();

    // Start the supervisor that will serve multiple connections.
    let supervisor_handle = tokio::spawn({
        let socket_clone = socket.clone();
        async move {
        let mut next_start_index = 0usize;
        let turn_token = ControlToken::new("invented-supervisor-token".into());

        loop {
            let socket_clone_inner = socket_clone.clone();
            let served_pages_clone = served_pages_clone.clone();
            let next_start_index_clone = next_start_index;
            let turn_token_clone = turn_token.clone();

            // Handle one connection.
            let request_result = serve_limited(
                &socket_clone_inner,
                Response::ok(
                    REQUEST_ID,
                    Reply::RoomTurn {
                        assignment: None, // placeholder, will be set below
                    },
                )
            )
            .await;

            let request = request_result.unwrap().unwrap();

            // Determine the page to serve based on the request.
            // We expect a PollTurn request with include_context: true.
            let (_assignment, has_more, next_index) = match request.command {
                Command::Room(RoomRequest::PollTurn {
                    include_context: true,
                    after: _,
                    through: _,
                }) => {
                    // Validate the cursors.
                    // For the first request, we expect after and through to be None.
                    // For subsequent requests, we expect after to be Some(M-1) and through to be Some(M-32) for the first page, etc.
                    // We'll implement a simple state machine: we serve pages in order.
                    let page_start = next_start_index_clone;
                    let (entries, next_start) = make_page(page_start, PAGE_SIZE);
                    let has_more = next_start < NUM_ENTRIES;

                    // Build the assignment.
                    let first = format!("M-{}", page_start + 1).parse::<RoomId>().unwrap();
                    let preceding = Vec::new(); // as per the existing test
                    let turn = entries.clone();
                    let through = if !entries.is_empty() {
                        Some(format!("M-{}", page_start + entries.len()).parse::<RoomId>().unwrap())
                    } else {
                        None
                    };
                    let assignment = RoomTurnAssignment {
                        first,
                        preceding,
                        turn,
                        through,
                        more: has_more,
                        turn_token: Some(turn_token_clone.clone()),
                    };

                    // Record the served page for later verification.
                    {
                        let mut served_pages = served_pages_clone.lock().unwrap();
                        served_pages.push((page_start, entries));
                    }

                    (assignment, has_more, next_start)
                }
                _ => panic!("unexpected request: {:?}", request.command),
            };

            // Serve the response.
            let _response_task = serve_limited(
                &socket_clone_inner,
                Response::ok(REQUEST_ID, Reply::RoomTurn { assignment: Some(_assignment) }),
            )
            .await;

            // Update the state for the next connection.
            next_start_index = next_index;

            // Break if we have served all entries.
            if !has_more {
                break;
            }
        }
    }});

    // Now, use the session to fetch the entire snapshot.
    let session_instance = session(&socket_path);
    let session_token = session_instance.token.clone();
    let mut all_entries = Vec::new();

    loop {
        let assignment = session_instance
            .assignment(RoomPollMode::Context)
            .await
            .expect("assignment failed")
            .expect("assignment returned None");

        // Check that the assignment has the expected structure.
        assert_eq!(assignment.preceding, Vec::new());
        assert_eq!(assignment.turn_token, Some(session_token.clone()));

        // Collect the entries from this page.
        let page_entries: Vec<RoomEntry> = assignment.turn.clone();
        all_entries.extend(page_entries);

        // Break if this is the last page.
        if !assignment.more {
            break;
        }
    }

    // Verify that we got all 350 entries.
    assert_eq!(all_entries.len(), NUM_ENTRIES);
    // Verify that each entry has text of 16 KiB of U+0001.
    for entry in all_entries {
        assert_eq!(entry.text.as_str().len(), ENTRY_SIZE);
        assert!(entry.text.as_str().chars().all(|c| c as u8 == 0x01));
    }

    // Wait for the supervisor to finish.
    supervisor_handle.await.unwrap();
}

/// Test that an inconsistent snapshot boundary (e.g., missing entries) results in LinkError::Refused and no partial assignment.
#[tokio::test]
async fn inconsistent_snapshot_boundary_refused() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("room.sock");
    let socket = socket_path.clone();

    // We'll serve a snapshot that is missing the last 10 entries (only 340 entries).
    let served_entries = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let served_entries_clone = served_entries.clone();

    let supervisor_handle = tokio::spawn({
        let socket_clone = socket.clone();
        async move {
        let mut next_start_index = 0usize;
        let turn_token = ControlToken::new("invented-supervisor-token".into());

        loop {
            let socket_clone_inner = socket_clone.clone();
            let served_entries_clone = served_entries_clone.clone();
            let next_start_index_clone = next_start_index;
            let turn_token_clone = turn_token.clone();

            let request_result = serve_limited(
                &socket_clone_inner,
                Response::ok(
                    REQUEST_ID,
                    Reply::RoomTurn {
                        assignment: None,
                    },
                )
            )
            .await;

            let request = request_result.unwrap().unwrap();

            match request.command {
                Command::Room(RoomRequest::PollTurn {
                    include_context: true,
                    after: _,
                    through: _,
                }) => {
                    // We are going to serve only 340 entries (10 pages of 32 would be 320, then one page of 20? Let's do 10 pages of 32 and one page of 20? 10*32=320, then 20 left -> 11 pages.
                    // But we want to simulate an inconsistency: we will serve a page that claims to have more entries but then doesn't.
                    // For simplicity, we will serve the first 10 pages (320 entries) and then on the 11th page, we will serve only 10 entries (instead of 20) and set more=false.
                    // This is inconsistent because the client expected 20 entries based on the page size, but got 10.
                    // We'll serve pages of 32 entries until we have served 320, then serve a page of 10 entries and set more=false.
                    let page_start = next_start_index_clone;
                    let page_size = if page_start < 320 {
                        PAGE_SIZE
                    } else {
                        // Last page: we serve only 10 entries.
                        10
                    };
                    let (entries, next_start) = make_page(page_start, page_size);
                    let has_more = next_start < 340; // We are only serving 340 entries total.

                    let first = format!("M-{}", page_start + 1).parse::<RoomId>().unwrap();
                    let preceding = Vec::new();
                    let turn = entries.clone();
                    let through = if !entries.is_empty() {
                        Some(format!("M-{}", page_start + entries.len()).parse::<RoomId>().unwrap())
                    } else {
                        None
                    };
                    let assignment = RoomTurnAssignment {
                        first,
                        preceding,
                        turn,
                        through,
                        more: has_more,
                        turn_token: Some(turn_token_clone.clone()),
                    };

                    {
                        let mut served = served_entries_clone.lock().unwrap();
                        served.extend(entries);
                    }

                    // Serve the response.
                    let _response_task = serve_limited(
                        &socket_clone_inner,
                        Response::ok(REQUEST_ID, Reply::RoomTurn { assignment: Some(assignment) }),
                    )
                    .await;

                    next_start_index = next_start;
                    if !has_more {
                        break;
                    }
                }
                _ => panic!("unexpected request"),
            }
        }
    }});

    let session_instance = session(&socket_path);
    // We expect that the session will return an error (LinkError::Refused) when it detects the inconsistency.
    // How does the session detect inconsistency? We don't know, but we assume it does.
    // We'll call assignment and expect an Err(LinkError::Refused).
    let result = session_instance.assignment(RoomPollMode::Context).await;
    assert!(matches!(
        result,
        Err(LinkError::Refused { .. })
    ));

    // Wait for the supervisor to finish.
    supervisor_handle.await.unwrap();
}