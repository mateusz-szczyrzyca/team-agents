//! The acknowledgement `agent stop` prints for a worker's run and the ordinary lines it prints otherwise.

use std::path::{Path, PathBuf};

use agent_core::protocol::{Command, Frame, Reply, Request, Response, Target};
use tokio::io::BufReader;
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

use super::*;
use crate::fixtures::task;
use crate::lines::{read_line, write_line};

/// A stand-in daemon that answers the status probe and the stop with `split` set to `acknowledgement`.
struct StopDaemon {
    /// The socket the client connects to.
    socket: PathBuf,
    /// The accepting task, aborted when the fixture is dropped.
    accepting: JoinHandle<()>,
}

impl StopDaemon {
    /// The socket.
    fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for StopDaemon {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

/// Starts the stand-in daemon in `dir`.
fn daemon(dir: &tempfile::TempDir, acknowledgement: Option<&str>) -> StopDaemon {
    let socket = dir.path().join("agent.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let acknowledgement = acknowledgement.map(str::to_owned);
    let accepting = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        while let Some(line) = read_line(&mut reader, 1 << 20).await.unwrap() {
            let (request, format) = Request::from_line_negotiated(&line).unwrap();
            let reply = match request.command {
                Command::Status(_) => Reply::Teams { teams: Vec::new() },
                Command::Stop(_) => Reply::Applied {
                    tasks: vec![task(1)],
                },
                ref other => panic!("unexpected command: {other:?}"),
            };
            let mut response = Response::ok(request.id, reply);
            response.split = acknowledgement.clone();
            write_line(
                &mut write,
                &Frame::Response(response).to_line_for(format).unwrap(),
            )
            .await
            .unwrap();
        }
    });
    StopDaemon { socket, accepting }
}

#[tokio::test]
async fn a_worker_stop_prints_its_acknowledgement() {
    let dir = tempfile::tempdir().unwrap();
    let acknowledgement =
        "stopped the worker's run of request H1 of claude-2: the request goes to another worker or back to its requester";
    let daemon = daemon(&dir, Some(acknowledgement));
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    stop(&mut connection, Target::Task(task(1)), &mut out)
        .await
        .unwrap();

    assert_eq!(String::from_utf8(out).unwrap(), format!("{acknowledgement}\n"));
}

#[tokio::test]
async fn an_ordinary_stop_prints_the_tasks_it_reached() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = daemon(&dir, None);
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    stop(&mut connection, Target::Task(task(1)), &mut out)
        .await
        .unwrap();

    assert_eq!(String::from_utf8(out).unwrap(), format!("Stopped {}\n", task(1)));
}
