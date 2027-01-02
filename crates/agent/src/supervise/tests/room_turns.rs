//! Room assignments are refreshed before launch and acknowledged only after spawn.
use super::*;
use agent_core::protocol::{RoomRequest, RoomTurnAssignment};
use agent_core::state::{RoomAuthor, RoomEntry, RoomKind};
use std::sync::Mutex;

fn assignment() -> RoomTurnAssignment {
    let entry = |id: &str, from, text: &str| RoomEntry {
        id: id.parse().unwrap(),
        at: "2026-12-29T02:00:00Z".parse().unwrap(),
        from,
        kind: RoomKind::Message,
        text: text.to_owned().try_into().unwrap(),
        to: None,
        reply_to: None,
    };
    RoomTurnAssignment {
        first: "M-1".parse().unwrap(),
        preceding: Vec::new(),
        turn: vec![
            entry("M-1", RoomAuthor::Human { login: None }, "opening message"),
            entry("M-2", RoomAuthor::Supervisor("zeta".parse().unwrap()), "earlier reply"),
        ],
        through: None,
        more: false,
    }
}

fn server(
    socket: &Path,
    assignment: Option<RoomTurnAssignment>,
) -> (tokio::task::JoinHandle<()>, Arc<Mutex<Vec<RoomRequest>>>) {
    let listener = UnixListener::bind(socket).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&requests);
    let handle = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: Request = serde_json::from_str(&line).unwrap();
            assert_eq!(request.token, Some(ControlToken::new("invented-room-token".into())));
            let Command::Room(room) = request.command else {
                panic!("expected room request")
            };
            let reply = match &room {
                RoomRequest::PollTurn {
                    include_context: true,
                    after: None,
                    through: None,
                } => Reply::RoomTurn {
                    assignment: assignment.clone(),
                },
                RoomRequest::StartTurn { .. } => Reply::Applied {
                    tasks: Vec::new(),
                    entry: None,
                },
                _ => panic!("unexpected room request"),
            };
            captured.lock().unwrap().push(room);
            send_frame(&mut write, &Frame::Response(Response::ok(request.id, reply))).await;
        }
    });
    (handle, requests)
}

async fn run(
    assigned: bool,
    missing_program: bool,
) -> (
    tempfile::TempDir,
    Vec<RoomRequest>,
    Result<(), super::super::model::ModelError>,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(dir.path()),
        "#!/bin/sh\nset -eu\nprintf launched > launched\n",
        std::time::Duration::from_secs(5),
    );
    if missing_program {
        config.agent_bin = dir.path().join("missing-agent");
    }
    let socket = dir.path().join("room.sock");
    let (server, requests) = server(&socket, assigned.then(assignment));
    let session = super::super::socket::RoomTurnSession {
        socket,
        token: ControlToken::new("invented-room-token".into()),
    };
    let runner = super::super::model::SandboxedModelRun::new(config);
    let result = runner.run_once_with_room(&[WakeEvent::Room], Some(&session)).await;
    let requests = requests.lock().unwrap().clone();
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    (dir, requests, result)
}

#[tokio::test]
async fn a_room_run_receives_the_snapshot_and_acknowledges_its_launch() {
    let before = Timestamp::now(&agent_runtime::clock::SystemClock).unwrap();
    let (dir, requests, result) = run(true, false).await;
    result.unwrap();
    assert!(dir.path().join("state/work/launched").exists());
    let wake = std::fs::read_to_string(dir.path().join("state/work/wake.md")).unwrap();
    assert!(wake.contains("opening message"));
    assert!(wake.contains("earlier reply"));
    assert!(wake.contains("supervisor:zeta"));
    assert!(
        matches!(requests.as_slice(), [RoomRequest::PollTurn { include_context: true, after: None, through: None }, RoomRequest::StartTurn { first, started }] if first.to_string() == "M-1" && *started >= before)
    );
}

#[tokio::test]
async fn a_failed_spawn_leaves_the_room_part_unacknowledged() {
    let (dir, requests, result) = run(true, true).await;
    let Err(super::super::model::ModelError::Io(operation, path, source)) = result else {
        panic!("a missing agent binary must fail with ModelError::Io, got {result:?}");
    };
    assert_eq!(operation, "spawn sandbox-exec");
    assert_eq!(path, dir.path().join("missing-agent"));
    assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
    assert!(matches!(
        requests.as_slice(),
        [RoomRequest::PollTurn {
            include_context: true,
            after: None,
            through: None
        }]
    ));
}

#[tokio::test]
async fn a_stale_room_assignment_does_not_launch_a_model() {
    let (dir, requests, result) = run(false, false).await;
    result.unwrap();
    assert!(!dir.path().join("state/work/launched").exists());
    assert!(matches!(
        requests.as_slice(),
        [RoomRequest::PollTurn {
            include_context: true,
            after: None,
            through: None
        }]
    ));
}

#[path = "room_carrier.rs"]
mod carrier;
