//! Selected credentials on actual socket requests, including repeated requests after a token rotation.

use super::*;
use crate::fixtures::task;
use crate::testing::{Answer, FakeDaemon};
use agent_core::protocol::{ControlToken, GateRequest, Target};

#[tokio::test]
async fn human_commands_read_the_owner_token_at_every_request_and_omit_it_when_absent() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        Answer::Lines(vec![
            Frame::Response(Response::ok(
                request.id,
                Reply::Applied {
                    tasks: vec![],
                    entry: None,
                },
            ))
            .to_line()
            .unwrap(),
        ])
    });
    let mut connection = Connection::connect_with_run(daemon.socket(), RunEnvironment::default())
        .await
        .unwrap();
    let command = Command::Stop(agent_core::protocol::ControlRequest {
        target: Target::Task(task(1)),
    });
    for token in [Some("owner-one"), Some("owner-two"), None] {
        let path = dir.path().join("control.token");
        match token {
            Some(value) => tokio::fs::write(&path, value).await.unwrap(),
            None => tokio::fs::remove_file(&path).await.unwrap(),
        }
        connection.request(Client::Cli, command.clone()).await.unwrap();
    }
    let requests = daemon.requests();
    for (index, token) in [Some("owner-one"), Some("owner-two"), None].into_iter().enumerate() {
        let mut expected = Request::new(
            RequestId(u64::try_from(index).unwrap() + 1),
            Client::Cli,
            command.clone(),
        );
        expected.token = token.map(|value| ControlToken::new(value.to_owned()));
        assert_eq!(requests[index], expected);
    }
    assert_eq!(
        requests[2].to_line().unwrap(),
        Request::new(RequestId(3), Client::Cli, command).to_line().unwrap()
    );
}

#[tokio::test]
async fn gate_inside_a_matching_run_sends_only_its_run_credential() {
    let dir = tempfile::tempdir().unwrap();
    tokio::fs::create_dir(dir.path().join("control.token")).await.unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        Answer::Lines(vec![
            Frame::Response(Response::error(
                request.id,
                Failure {
                    kind: agent_core::protocol::FailureKind::Refused,
                    message: "fixture gate refusal".to_owned(),
                },
            ))
            .to_line()
            .unwrap(),
        ])
    });
    let run = RunEnvironment {
        task: Some(task(1).to_string().into()),
        token: Some("run-only".into()),
        home: Some(dir.path().to_owned()),
        supervisor: None,
    };
    let mut connection = Connection::connect_with_run(daemon.socket(), run).await.unwrap();
    let error = crate::commands::gate::gate(&mut connection, task(1), &mut Vec::new())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        crate::commands::gate::GateError::Client(ClientError::Refused(_))
    ));
    let mut expected = Request::new(
        RequestId(1),
        Client::Run { task: task(1) },
        Command::Gate(GateRequest { task: task(1) }),
    );
    expected.token = Some(ControlToken::new("run-only".to_owned()));
    assert_eq!(daemon.requests(), [expected]);
}

#[tokio::test]
async fn negotiated_reconnects_keep_the_run_identity_and_never_read_owner_credentials() {
    let dir = tempfile::tempdir().unwrap();
    tokio::fs::create_dir(dir.path().join("control.token")).await.unwrap();
    let socket = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let serving = tokio::spawn(async move {
        let mut requests = Vec::new();
        for attempt in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let line = read_line(&mut BufReader::new(read), 1 << 20).await.unwrap().unwrap();
            let request = Request::from_line_negotiated(&line).unwrap().0;
            if attempt == 1 {
                let line = Frame::Response(Response::ok(request.id, Reply::Teams { teams: vec![] }))
                    .to_line()
                    .unwrap();
                write_line(&mut write, &line).await.unwrap();
            }
            requests.push(request);
        }
        requests
    });
    let run = RunEnvironment {
        task: Some(task(1).to_string().into()),
        token: Some("run-only".into()),
        home: Some(dir.path().to_owned()),
        supervisor: None,
    };
    let mut connection = Connection::connect_with_run(&socket, run).await.unwrap();
    assert_eq!(
        connection
            .request(
                Client::Cli,
                Command::Status(agent_core::protocol::StatusRequest { target: None })
            )
            .await
            .unwrap(),
        Reply::Teams { teams: vec![] }
    );
    let requests = serving.await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.client, Client::Run { task: task(1) });
        assert_eq!(request.token, Some(ControlToken::new("run-only".to_owned())));
    }
}

#[test]
fn run_environment_reads_all_three_named_variables_without_exposing_the_token() {
    use crate::environment::{RUN_HOME_VARIABLE, RUN_TASK_VARIABLE, RUN_TOKEN_VARIABLE};
    let mut names = Vec::new();
    let run = RunEnvironment::read_from(|name| {
        names.push(name.to_owned());
        match name {
            RUN_TASK_VARIABLE => Some(task(1).to_string().into()),
            RUN_TOKEN_VARIABLE => Some("capture-secret".into()),
            RUN_HOME_VARIABLE => Some("/example/home".into()),
            other => panic!("unexpected variable {other}"),
        }
    });
    assert_eq!(names, [RUN_TASK_VARIABLE, RUN_TOKEN_VARIABLE, RUN_HOME_VARIABLE]);
    assert_eq!(run.task, Some(task(1).to_string().into()));
    assert_eq!(run.token, Some("capture-secret".into()));
    assert_eq!(run.home, Some(PathBuf::from("/example/home")));
    assert!(!format!("{run:?}").contains("capture-secret"));
}
