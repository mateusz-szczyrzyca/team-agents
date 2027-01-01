//! Stop requests of a run and of a human: a run sends Stop directly, a human negotiates split replies.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_core::protocol::{
    Client, Command, ControlRequest, ControlToken, Frame, Reply, ReplyFormat, Request, Response, StatusRequest, Target,
};
use tokio::io::BufReader;
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

use super::*;
use crate::fixtures::task;
use crate::lines::{read_line, write_line};

/// A stand-in daemon that records each request with the format it was sent in and answers status and stop.
struct StopDaemon {
    /// The socket the client connects to.
    socket: PathBuf,
    /// The requests received so far, with the format they were sent in.
    seen: Arc<Mutex<Vec<(Request, ReplyFormat)>>>,
    /// The accepting task, aborted when the fixture is dropped.
    accepting: JoinHandle<()>,
}

impl StopDaemon {
    /// Starts the stand-in daemon in `dir`, answering a stop with `acknowledgement` when it has one.
    fn serve(dir: &Path, acknowledgement: Option<&str>) -> Self {
        let socket = dir.join("agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let acknowledgement = acknowledgement.map(str::to_owned);
        let accepting = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let record = Arc::clone(&record);
                let acknowledgement = acknowledgement.clone();
                connections.spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut reader = BufReader::new(read);
                    while let Some(line) = read_line(&mut reader, 1 << 20).await.unwrap() {
                        let (request, format) = Request::from_line_negotiated(&line).unwrap();
                        let reply = match &request.command {
                            Command::Status(_) => Reply::Teams { teams: Vec::new() },
                            Command::Stop(_) => Reply::Applied {
                                tasks: vec![task(1)],
                                entry: None,
                            },
                            other => panic!("unexpected command: {other:?}"),
                        };
                        let mut response = Response::ok(request.id, reply);
                        if matches!(request.command, Command::Stop(_)) {
                            response.split = acknowledgement.clone();
                        }
                        record.lock().unwrap().push((request, format));
                        write_line(&mut write, &Frame::Response(response).to_line_for(format).unwrap())
                            .await
                            .unwrap();
                    }
                });
            }
        });
        Self {
            socket,
            seen,
            accepting,
        }
    }

    /// The socket.
    fn socket(&self) -> &Path {
        &self.socket
    }

    /// The requests received so far, with the format they were sent in.
    fn requests(&self) -> Vec<(Request, ReplyFormat)> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for StopDaemon {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

#[tokio::test]
async fn a_run_stop_is_sent_directly_without_negotiation() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = StopDaemon::serve(dir.path(), Some("acknowledgement"));
    let run = RunEnvironment {
        task: Some(task(1).to_string().into()),
        token: Some("run-only".into()),
        home: Some(dir.path().to_owned()),
        supervisor: None,
    };
    let mut connection = Connection::connect_with_run(daemon.socket(), run).await.unwrap();
    let command = Command::Stop(ControlRequest {
        target: Target::Task(task(1)),
    });

    let reply = connection.request_stop(Client::Cli, command.clone()).await.unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    assert_eq!(connection.split_acknowledgement(), None);
    let requests = daemon.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let (request, format) = &requests[0];
    assert_eq!(*format, ReplyFormat::Legacy);
    assert_eq!(request.client, Client::Run { task: task(1) });
    assert_eq!(request.token, Some(ControlToken::new("run-only".to_owned())));
    assert_eq!(request.command, command);
}

#[tokio::test]
async fn a_stop_from_another_home_negotiates_split_replies() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let daemon = StopDaemon::serve(dir.path(), Some("stopped the worker's run"));
    let run = RunEnvironment {
        task: Some(task(1).to_string().into()),
        token: Some("run-only".into()),
        home: Some(other.path().to_owned()),
        supervisor: None,
    };
    let mut connection = Connection::connect_with_run(daemon.socket(), run).await.unwrap();
    let command = Command::Stop(ControlRequest {
        target: Target::Task(task(1)),
    });

    let reply = connection.request_stop(Client::Cli, command.clone()).await.unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    assert_eq!(connection.split_acknowledgement(), Some("stopped the worker's run"));
    let requests = daemon.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(matches!(
        requests[0].0.command,
        Command::Status(StatusRequest { target: None })
    ));
    assert_eq!(requests[0].1, ReplyFormat::Split);
    assert_eq!(requests[1].0.command, command);
    assert_eq!(requests[1].1, ReplyFormat::Split);
    assert_eq!(requests[1].0.client, Client::Cli);
}
