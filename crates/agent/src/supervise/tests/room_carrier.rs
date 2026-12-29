//! A spawned carrier receives its credential through a private stdin handover.
use super::*;

async fn run(assigned: bool) -> (tempfile::TempDir, Result<(), super::super::super::model::ModelError>) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(dir.path()),
        "#!/bin/sh\nset -eu\nprintf '%s' \"${AGENT_ROOM_TURN-unset}\" > credential\n",
        std::time::Duration::from_secs(5),
    );
    config
        .account_env
        .insert("AGENT_ROOM_TURN".parse().unwrap(), "unrelated-inherited-value".into());
    config.agent_bin = dir.path().join("bin/carrier-wrapper");
    write_executable(
        &config.agent_bin,
        "#!/bin/sh\nset -eu\nshift 4\nif [ \"${AGENT_ROOM_TURN_FROM_STDIN-}\" = 1 ]; then\n  AGENT_ROOM_TURN=$(cat)\n  export AGENT_ROOM_TURN\nfi\nunset AGENT_ROOM_TURN_FROM_STDIN\nexec \"$@\"\n",
    );
    let socket = dir.path().join("carrier.sock");
    let server = if assigned {
        let listener = UnixListener::bind(&socket).unwrap();
        Some(tokio::spawn(async move {
            for index in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut reader = BufReader::new(read);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let request: Request = serde_json::from_str(&line).unwrap();
                let reply = if index == 0 {
                    assert!(matches!(request.command, Command::Room(RoomRequest::PollTurn { .. })));
                    Reply::RoomTurn {
                        assignment: Some(assignment()),
                    }
                } else {
                    assert!(matches!(request.command, Command::Room(RoomRequest::StartTurn { .. })));
                    Reply::RoomTurnStarted {
                        credential: ControlToken::new("invented-carrying-value".into()),
                    }
                };
                send_frame(&mut write, &Frame::Response(Response::ok(request.id, reply))).await;
            }
        }))
    } else {
        None
    };
    let session = super::super::super::socket::RoomTurnSession {
        socket,
        token: ControlToken::new("invented-auth".into()),
    };
    let runner = super::super::super::model::SandboxedModelRun::new(config);
    let event = if assigned { WakeEvent::Room } else { WakeEvent::Tick };
    let result = runner.run_once_with_room(&[event], Some(&session)).await;
    if let Some(server) = server {
        server.await.unwrap();
    }
    (dir, result)
}

#[tokio::test]
async fn the_room_credential_reaches_only_the_carrying_run() {
    let (dir, result) = run(true).await;
    assert!(matches!(&result, Ok(())), "{result:?}");
    result.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("state/work/credential")).unwrap(),
        "invented-carrying-value"
    );
    let wake = std::fs::read_to_string(dir.path().join("state/work/wake.md")).unwrap();
    assert!(!wake.contains("invented-carrying-value"));
}

#[tokio::test]
async fn an_unrelated_supervisor_run_does_not_inherit_room_authority() {
    let (dir, result) = run(false).await;
    assert!(matches!(&result, Ok(())), "{result:?}");
    result.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("state/work/credential")).unwrap(),
        "unset"
    );
}
