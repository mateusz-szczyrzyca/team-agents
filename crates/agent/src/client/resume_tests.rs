//! Resume capability negotiation sends the mutation exactly once.
use super::*;
use agent_core::protocol::{ControlRequest, StatusRequest, Target};
use tokio::io::AsyncBufReadExt;

fn resume() -> Command {
    Command::Resume(ControlRequest {
        target: Target::Task(crate::fixtures::task(2)),
    })
}

#[tokio::test]
async fn resume_upgrades_a_cached_older_format_with_a_read_only_probe() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut seen = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            let (request, format) = Request::from_line_negotiated(&line).unwrap();
            seen.push((request.command.clone(), format));
            let reply = match &request.command {
                Command::Status(_) => Reply::Teams { teams: Vec::new() },
                Command::Resume(_) => Reply::ResumedOutsideRound {
                    tasks: vec![crate::fixtures::task(2)],
                    outside: vec![crate::fixtures::task(2)],
                },
                other => panic!("unexpected command {other:?}"),
            };
            let line = Frame::Response(Response::ok(request.id, reply))
                .to_line_for(format)
                .unwrap();
            write_line(&mut writer, &line).await.unwrap();
        }
        seen
    });
    let mut connection = Connection::connect(&socket).await.unwrap();
    connection
        .request(Client::Cli, Command::Status(StatusRequest { target: None }))
        .await
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            connection.request(Client::Cli, resume()).await.unwrap(),
            Reply::ResumedOutsideRound {
                tasks: vec![crate::fixtures::task(2)],
                outside: vec![crate::fixtures::task(2)]
            }
        );
    }
    drop(connection);
    let seen = server.await.unwrap();
    assert_eq!(
        seen,
        vec![
            (Command::Status(StatusRequest { target: None }), ReplyFormat::Executor),
            (Command::Status(StatusRequest { target: None }), ReplyFormat::Resume),
            (resume(), ReplyFormat::Resume),
            (resume(), ReplyFormat::Resume),
        ]
    );
}

#[tokio::test]
async fn an_old_daemon_receives_resume_only_once_after_rejected_probes() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = crate::testing::FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        let reply = match &request.command {
            Command::Status(_) => Reply::Teams { teams: Vec::new() },
            Command::Resume(_) => Reply::Applied {
                tasks: vec![crate::fixtures::task(2)],
                entry: None,
            },
            other => panic!("unexpected command {other:?}"),
        };
        crate::testing::Answer::Lines(vec![
            Frame::Response(Response::ok(request.id, reply)).to_line().unwrap(),
        ])
    });
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    assert_eq!(
        connection.request(Client::Cli, resume()).await.unwrap(),
        Reply::Applied {
            tasks: vec![crate::fixtures::task(2)],
            entry: None,
        }
    );
    assert_eq!(
        daemon
            .requests()
            .iter()
            .filter(|request| matches!(request.command, Command::Resume(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn a_closed_connection_after_resume_does_not_repeat_the_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = crate::testing::FakeDaemon::serve(&dir.path().join("agent.sock"), |request| match &request.command {
        Command::Status(_) => crate::testing::Answer::Lines(vec![
            Frame::Response(Response::ok(request.id, Reply::Teams { teams: Vec::new() }))
                .to_line()
                .unwrap(),
        ]),
        Command::Resume(_) => crate::testing::Answer::Close,
        other => panic!("unexpected command {other:?}"),
    });
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    assert!(matches!(
        connection.request(Client::Cli, resume()).await,
        Err(ClientError::Closed)
    ));
    assert_eq!(
        daemon
            .requests()
            .iter()
            .filter(|request| matches!(request.command, Command::Resume(_)))
            .count(),
        1
    );
}
