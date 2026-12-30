//! Removal waits for the daemon's final outcome even when deletion exceeds the ordinary request timeout.

use agent_core::ids::TeamId;
use agent_core::protocol::{Client, Command, Frame, Removal, RemoveRequest, Reply, Request, Response};

use super::remove;
use crate::client::{Connection, REQUEST_TIMEOUT};

#[tokio::test(start_paused = true)]
async fn the_remove_command_waits_past_the_request_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("agent.sock");
    let team: TeamId = "team-20261230-021358-8eot".parse().unwrap();
    let removed_team = team.clone();
    let expected_request = Command::Remove(RemoveRequest {
        team: team.clone(),
        force: false,
    });
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let serving = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = tokio::io::BufReader::new(read);
        let line = crate::lines::read_line(&mut reader, 1 << 20).await.unwrap().unwrap();
        let request = Request::from_line(&line).unwrap();
        assert_eq!(request.client, Client::Cli);
        assert_eq!(request.command, expected_request);
        tokio::time::sleep(REQUEST_TIMEOUT * 10).await;
        let removal = Removal {
            team: removed_team,
            stopped: vec![],
            tasks: vec![],
            bundle: None,
            bundled: vec![],
            branches: vec![],
            closed_pull_requests: vec![],
            dirty_worktrees: vec![],
            freed_bytes: 123,
            left_behind: vec![],
        };
        let answer = Frame::Response(Response::ok(
            request.id,
            Reply::Removed {
                removal: Box::new(removal),
            },
        ))
        .to_line()
        .unwrap();
        crate::lines::write_line(&mut write, &answer).await.unwrap();
    });
    let mut connection = Connection::connect(&socket).await.unwrap();
    let mut output = Vec::new();

    let result = remove(&mut connection, team, false, &mut output).await;

    tokio::time::timeout(REQUEST_TIMEOUT * 20, serving)
        .await
        .expect("the stand-in daemon never got the request")
        .unwrap();
    result.expect("removal must wait for the daemon beyond the ordinary request timeout");
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "Removed team team-20261230-021358-8eot: 0 task(s).\n  freed 123 bytes\n"
    );
}
