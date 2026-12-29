use super::*;
use agent_core::protocol::{MAX_FRAME_BYTES, Response, RoomRequest, RoomTurnAssignment};
use agent_core::state::{RoomAuthor, RoomEntry, RoomId, RoomKind, RoomText, Timestamp};

const NUM_ENTRIES: usize = 350;
const PAGE_SIZE: usize = 32;
const ENTRY_SIZE: usize = 16 * 1024;

/// Builds the legal maximum-size text that expands sixfold in JSON.
fn entry(index: usize) -> RoomEntry {
    RoomEntry {
        id: format!("M-{index}").parse().unwrap(),
        at: "2026-12-29T02:00:00Z".parse::<Timestamp>().unwrap(),
        from: RoomAuthor::Human { login: None },
        kind: RoomKind::Message,
        text: RoomText::try_from("\u{1}".repeat(ENTRY_SIZE)).unwrap(),
        to: None,
        reply_to: None,
    }
}

/// Binds before the client starts and serves one bounded response per connection.
fn serve_pages(path: &Path, inconsistent: bool) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(path).unwrap();
    tokio::spawn(async move {
        let first: RoomId = "M-1".parse().unwrap();
        let through: RoomId = "M-350".parse().unwrap();
        let credential = ControlToken::new("invented-carrying-token".into());
        for start in (0..NUM_ENTRIES).step_by(PAGE_SIZE) {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let line = read_line_into(&mut BufReader::new(read), &mut Vec::new(), MAX_FRAME_BYTES)
                .await
                .unwrap()
                .unwrap();
            let request: Request = serde_json::from_str(&line).unwrap();
            let after = (start != 0).then(|| format!("M-{start}").parse::<RoomId>().unwrap());
            assert_eq!(
                request.command,
                Command::Room(RoomRequest::PollTurn {
                    include_context: true,
                    after,
                    through: (start != 0).then(|| through.clone()),
                })
            );
            assert_eq!(
                request.token,
                Some(ControlToken::new("invented-supervisor-token".into()))
            );
            if start == 0 {
                assert!(request.turn_token.is_some());
            } else {
                assert_eq!(request.turn_token, Some(credential.clone()));
            }
            let end = (start + PAGE_SIZE).min(NUM_ENTRIES);
            let assignment = RoomTurnAssignment {
                first: first.clone(),
                preceding: Vec::new(),
                turn: ((start + 1)..=end).map(entry).collect(),
                through: Some(if inconsistent && start != 0 {
                    "M-349".parse().unwrap()
                } else {
                    through.clone()
                }),
                more: end < NUM_ENTRIES,
                turn_token: Some(credential.clone()),
            };
            let frame = Frame::Response(Response::ok(
                REQUEST_ID,
                Reply::RoomTurn {
                    assignment: Some(assignment),
                },
            ))
            .to_line()
            .unwrap();
            let checked = read_line_into(&mut BufReader::new(frame.as_bytes()), &mut Vec::new(), MAX_FRAME_BYTES)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(checked, frame.trim_end_matches('\n'));
            write.write_all(frame.as_bytes()).await.unwrap();
            write.flush().await.unwrap();
            if inconsistent && start != 0 {
                break;
            }
        }
    })
}

#[tokio::test]
async fn snapshot_transfer_returns_complete_ordered_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("room.sock");
    let server = serve_pages(&path, false);
    let assignment = session(&path).assignment(RoomPollMode::Context).await.unwrap().unwrap();
    server.await.unwrap();
    assert_eq!(assignment.first, "M-1".parse().unwrap());
    assert_eq!(assignment.through, Some("M-350".parse().unwrap()));
    assert_eq!(
        assignment.turn_token,
        Some(ControlToken::new("invented-carrying-token".into()))
    );
    assert!(!assignment.more);
    assert_eq!(assignment.preceding, Vec::new());
    assert_eq!(assignment.turn.len(), NUM_ENTRIES);
    for (index, actual) in assignment.turn.iter().enumerate() {
        assert_eq!(*actual, entry(index + 1));
    }
}

#[tokio::test]
async fn inconsistent_snapshot_boundary_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("room.sock");
    let server = serve_pages(&path, true);
    let result = session(&path).assignment(RoomPollMode::Context).await;
    server.await.unwrap();
    assert!(matches!(result, Err(LinkError::Refused(_))));
}
