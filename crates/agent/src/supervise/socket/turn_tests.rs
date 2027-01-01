//! Authenticated room requests preserve assignment identity and typed refusals.
use super::*;
use agent_core::protocol::{Failure, FailureKind, Response, RoomRequest, RoomTurnAssignment};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt},
    net::UnixListener,
};

impl RoomTurnSession {
    /// Legacy boolean adapter used by the existing launch protocol tests.
    pub(crate) async fn started(
        &self,
        first: agent_core::state::RoomId,
        started: Timestamp,
    ) -> Result<bool, LinkError> {
        Ok(matches!(self.launch(first, started).await?, RoomLaunch::Started(_)))
    }
}

fn serve(path: &Path, response: Response) -> tokio::task::JoinHandle<Request> {
    let listener = UnixListener::bind(path).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await.unwrap();
        let request = serde_json::from_str(&line).unwrap();
        let line = Frame::Response(response).to_line().unwrap();
        write.write_all(line.as_bytes()).await.unwrap();
        request
    })
}
fn session(path: &Path) -> RoomTurnSession {
    RoomTurnSession {
        socket: path.to_owned(),
        token: ControlToken::new("invented-supervisor-token".into()),
    }
}

mod paging;
#[tokio::test]
async fn room_poll_carries_the_supervisor_token_and_context_choice() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("room.sock");
    let assignment = RoomTurnAssignment {
        first: "M-7".parse().unwrap(),
        preceding: vec![],
        turn: vec![],
        through: None,
        more: false,
    };
    let server = serve(
        &socket,
        Response::ok(
            REQUEST_ID,
            Reply::RoomTurn {
                assignment: Some(assignment.clone()),
            },
        ),
    );
    assert_eq!(
        session(&socket).assignment(RoomPollMode::Context).await.unwrap(),
        Some(assignment)
    );
    let request = server.await.unwrap();
    assert_eq!(request.token, Some(session(&socket).token));
    assert_eq!(
        request.command,
        Command::Room(RoomRequest::PollTurn {
            include_context: true,
            after: None,
            through: None
        })
    );
}
#[tokio::test]
async fn launch_acknowledgement_carries_the_actual_start_time() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("room.sock");
    let server = serve(
        &socket,
        Response::ok(
            REQUEST_ID,
            Reply::Applied {
                tasks: vec![],
                entry: None,
            },
        ),
    );
    let first = "M-7".parse().unwrap();
    let started: Timestamp = "2026-12-29T02:00:00Z".parse().unwrap();
    assert!(session(&socket).started(first, started).await.unwrap());
    let request = server.await.unwrap();
    assert_eq!(request.token, Some(session(&socket).token));
    assert_eq!(
        request.command,
        Command::Room(RoomRequest::StartTurn {
            first: "M-7".parse().unwrap(),
            started
        })
    );
}
#[tokio::test]
async fn a_stale_launch_acknowledgement_is_distinct_from_a_link_failure() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("room.sock");
    let server = serve(
        &socket,
        Response::error(
            REQUEST_ID,
            Failure {
                kind: FailureKind::Conflict,
                message: "part has advanced".into(),
            },
        ),
    );
    assert!(
        !session(&socket)
            .started("M-7".parse().unwrap(), "2026-12-29T02:00:00Z".parse().unwrap())
            .await
            .unwrap()
    );
    tokio::time::timeout(Duration::from_secs(1), server)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        session(&dir.path().join("missing.sock"))
            .started("M-7".parse().unwrap(), "2026-12-29T02:00:00Z".parse().unwrap())
            .await,
        Err(LinkError::Connect(..))
    ));
}
