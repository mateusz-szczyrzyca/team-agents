//! Recovery when the daemon refuses a retained room context.
use super::*;
use agent_core::protocol::{Failure, FailureKind, RoomRequest};
use std::sync::Mutex;

async fn run_refused_context(
    events: &[WakeEvent],
) -> (
    tempfile::TempDir,
    Vec<Command>,
    Result<(), super::super::model::ModelError>,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(dir.path()),
        "#!/bin/sh\nset -eu\nprintf launched > launched\n",
        std::time::Duration::from_secs(5),
    );
    let socket = dir.path().join("room.sock");
    let listener = UnixListener::bind(&socket).expect("bind the fake socket");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&requests);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept the poll");
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await.expect("read the poll");
        let request: Request = serde_json::from_str(&line).expect("decode the poll");
        captured
            .lock()
            .expect("lock captured requests")
            .push(request.command.clone());
        send_frame(
            &mut write,
            &Frame::Response(Response::error(
                request.id,
                Failure {
                    kind: FailureKind::Internal,
                    message: "invented retained room context failure".to_owned(),
                },
            )),
        )
        .await;
    });
    let session = super::super::socket::RoomTurnSession {
        socket,
        token: ControlToken::new("invented-room-token".into()),
    };
    let runner = super::super::model::SandboxedModelRun::new(config);
    let result = runner.run_once_with_room(events, Some(&session)).await;
    server.await.expect("the one poll is answered");
    let requests = requests.lock().expect("lock captured requests").clone();
    (dir, requests, result)
}

#[tokio::test]
async fn refused_context_keeps_non_room_events_and_launches_the_model() {
    let (dir, requests, result) = run_refused_context(&[WakeEvent::Question, WakeEvent::Room]).await;

    result.expect("a refused room context must not prevent the ordinary wake");
    assert!(dir.path().join("state/work/launched").exists());
    let wake = std::fs::read_to_string(dir.path().join("state/work/wake.md")).expect("read wake.md");
    assert!(wake.contains("- question\n"));
    assert!(!wake.contains("- room\n"));
    assert!(!wake.contains("# Room context"));
    assert_eq!(
        requests,
        vec![Command::Room(RoomRequest::PollTurn {
            include_context: true,
            after: None,
            through: None
        })]
    );
}

#[tokio::test]
async fn refused_context_for_only_room_event_does_not_launch_the_model() {
    let (dir, requests, result) = run_refused_context(&[WakeEvent::Room]).await;

    result.expect("a refused room context must not fail the room-only wake");
    assert!(!dir.path().join("state/work/launched").exists());
    assert_eq!(
        requests,
        vec![Command::Room(RoomRequest::PollTurn {
            include_context: true,
            after: None,
            through: None
        })]
    );
}
