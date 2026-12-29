//! Carrying authority is never silently discarded when a pipe is unavailable.
use super::*;
use agent_core::protocol::{ControlToken, Frame, Reply, Request, Response, RoomTurnAssignment};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn session() -> (
    tempfile::TempDir,
    super::super::socket::RoomTurnSession,
    tokio::task::JoinHandle<()>,
) {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("room.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await.unwrap();
        let request: Request = serde_json::from_str(&line).unwrap();
        let frame = Frame::Response(Response::ok(
            request.id,
            Reply::RoomTurnStarted {
                credential: ControlToken::new("invented-handover".into()),
            },
        ));
        let mut bytes = serde_json::to_vec(&frame).unwrap();
        bytes.push(b'\n');
        write.write_all(&bytes).await.unwrap();
    });
    (
        directory,
        super::super::socket::RoomTurnSession {
            socket,
            token: ControlToken::new("invented-auth".into()),
        },
        server,
    )
}

fn assignment() -> RoomTurnAssignment {
    RoomTurnAssignment {
        first: "M-1".parse().unwrap(),
        preceding: vec![],
        turn: vec![],
        through: None,
        more: false,
    }
}

#[tokio::test]
async fn missing_handover_is_reported_instead_of_discarding_issued_authority() {
    let (_directory, session, server) = session().await;
    let result = acknowledge_room(Some(&session), Some(&assignment()), None).await;
    server.await.unwrap();
    assert!(matches!(result, Err(ModelError::RoomHandover(source)) if source.kind() == io::ErrorKind::BrokenPipe));
}

#[tokio::test]
async fn a_closed_handover_preserves_the_pipe_error() {
    let (_directory, session, server) = session().await;
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let handover = child.stdin.take();
    assert!(child.wait().await.unwrap().success());
    let result = acknowledge_room(Some(&session), Some(&assignment()), handover).await;
    server.await.unwrap();
    assert!(matches!(result, Err(ModelError::RoomHandover(source)) if source.kind() == io::ErrorKind::BrokenPipe));
}
