//! Tests of the supervisor's connection to the daemon's supervisor socket, against a fake daemon on a temporary socket.



use agent_core::protocol::{Command, ControlToken, Event, EventKind, Frame, Reply, Request, Response};
use agent_core::state::Timestamp;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

use super::socket::{LinkError, SupervisorLink, read_token};

/// Writes one frame as a JSON line.
async fn send_frame(write: &mut (impl AsyncWriteExt + Unpin), frame: &Frame) {
    let line = serde_json::to_string(frame).expect("a frame encodes");
    write.write_all(format!("{line}\n").as_bytes()).await.expect("the fake daemon writes");
}

#[tokio::test]
async fn subscribe_sends_the_token_and_reads_the_events() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let listener = UnixListener::bind(&socket).expect("bind the fake socket");
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let line = BufReader::new(read).lines().next_line().await.expect("read").expect("a request line");
        let request: Request = serde_json::from_str(&line).expect("a request");
        send_frame(&mut write, &Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] }))).await;
        let question = EventKind::QuestionAsked {
            team: "team-20261226-223629-74zz".parse().expect("a team id"),
            task: "task-20261226-223629-1t4c".parse().expect("a task id"),
            number: std::num::NonZeroU32::MIN,
        };
        let at: Timestamp = "2026-12-27T00:00:00Z".parse().expect("a timestamp");
        send_frame(&mut write, &Frame::Event(Event::new(at, question))).await;
        request
    });

    let mut link = SupervisorLink::connect(&socket, ControlToken::new("token-alpha".to_owned()))
        .await
        .expect("connect to the fake socket");
    link.subscribe().await.expect("the subscription is accepted");
    let event = link.next_event().await.expect("an event").expect("the event frame");

    let request = server.await.expect("the fake daemon ends");
    assert!(matches!(request.command, Command::Subscribe(_)));
    assert_eq!(request.token, Some(ControlToken::new("token-alpha".to_owned())));
    assert!(matches!(event.event, EventKind::QuestionAsked { .. }));
}

#[tokio::test]
async fn read_token_returns_the_content_of_the_token_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("token"), "token-alpha\n").expect("write the token");

    let token = read_token(dir.path()).await.expect("the token is read");

    assert_eq!(token, ControlToken::new("token-alpha".to_owned()));
}

#[tokio::test]
async fn connect_to_a_missing_socket_is_a_connect_error() {
    let dir = tempfile::tempdir().expect("temp dir");

    let error = SupervisorLink::connect(&dir.path().join("missing.sock"), ControlToken::new("t".to_owned()))
        .await
        .err()
        .expect("no socket to connect to");

    assert!(matches!(error, LinkError::Connect { .. }), "{error}");
}

