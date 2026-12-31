//! The acknowledgement the changing commands print when the daemon retained their request as a proposal.

use std::path::{Path, PathBuf};

use agent_core::ids::{AgentName, RoundId};
use agent_core::kinds::Role;
use agent_core::protocol::{Command, ControlRequest, Frame, Reply, Request, Response, Target};
use agent_core::state::ProposalId;
use tokio::io::BufReader;
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

use super::accept::accept;
use super::add::add;
use super::control;
use super::notify::notify;
use super::remove::remove;
use super::renew::renew;
use super::swap::swap;
use crate::client::Connection;
use crate::fixtures::{member, normal, task, team_id};
use crate::lines::{read_line, write_line};
use crate::testing::{Answer, FakeDaemon};

/// The acknowledgement a command prints for the proposal the daemon retained.
const ACKNOWLEDGEMENT: &[u8] = b"proposed P-1, waits for agreement\n";

/// The proposal the daemon retained.
fn proposal() -> ProposalId {
    "P-1".parse().unwrap()
}

/// The reply the daemon gives to a command it retained as a proposal.
fn proposed() -> Reply {
    Reply::Proposed { id: proposal() }
}

/// The line the daemon sends for the proposal it retained.
fn proposed_line(request: &Request) -> String {
    Frame::Response(Response::ok(request.id, proposed())).to_line().unwrap()
}

/// The round the add command adds an agent to.
fn round() -> RoundId {
    "round-20261111-153001-k3x9".parse().unwrap()
}

/// The agent the add and swap commands give a task to.
fn agent() -> AgentName {
    "glm-1".parse().unwrap()
}

/// Asserts that the command succeeded and printed the acknowledgement of the retained proposal.
fn assert_acknowledged<E: std::fmt::Display>(result: Result<(), E>, out: &[u8]) {
    if let Err(error) = result {
        panic!("the command must succeed: {error}");
    }
    assert_eq!(out, ACKNOWLEDGEMENT, "the command prints the acknowledgement");
}

/// A daemon that speaks the negotiated protocol, as the add and swap commands ask for.
#[derive(Debug)]
pub(super) struct NegotiatedDaemon {
    /// The socket the client connects to.
    socket: PathBuf,
    /// The task that accepts the connection.
    accepting: JoinHandle<()>,
}

impl NegotiatedDaemon {
    /// The socket.
    pub(super) fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for NegotiatedDaemon {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

/// A daemon that answers every request with `answer`, in the format the request asked for.
pub(super) fn negotiated_daemon(
    dir: &tempfile::TempDir,
    answer: impl Fn(&Request) -> Reply + Send + Sync + 'static,
) -> NegotiatedDaemon {
    let socket = dir.path().join("agent.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let accepting = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        while let Some(line) = read_line(&mut reader, 1 << 20).await.unwrap() {
            let (request, format) = Request::from_line_negotiated(&line).unwrap();
            let response = Response::ok(request.id, answer(&request));
            write_line(&mut write, &Frame::Response(response).to_line_for(format).unwrap())
                .await
                .unwrap();
        }
    });
    NegotiatedDaemon { socket, accepting }
}

/// The control commands acknowledge the proposal the daemon retained instead of naming the tasks it reached.
#[tokio::test]
async fn the_control_command_acknowledges_a_retained_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        Answer::Lines(vec![proposed_line(request)])
    });
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    let result = control::applied(
        &mut connection,
        Command::Pause(ControlRequest {
            target: Target::Task(task(1)),
        }),
        "Paused",
        &mut out,
    )
    .await;

    assert_acknowledged(result, &out);
}

/// The notify command acknowledges the proposal the daemon retained instead of naming its sender.
#[tokio::test]
async fn the_notify_command_acknowledges_a_retained_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        Answer::Lines(vec![proposed_line(request)])
    });
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    let result = notify(
        &mut connection,
        "A title".to_owned(),
        "The text of the notification.".to_owned(),
        &mut out,
    )
    .await;

    assert_acknowledged(result, &out);
}

/// The renew command acknowledges the proposal the daemon retained instead of naming the tasks it reached.
#[tokio::test]
async fn the_renew_command_acknowledges_a_retained_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        Answer::Lines(vec![proposed_line(request)])
    });
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    let result = renew(&mut connection, Target::Task(task(1)), &mut out).await;

    assert_acknowledged(result, &out);
}

/// The remove command acknowledges the proposal the daemon retained instead of naming what it removed.
#[tokio::test]
async fn the_remove_command_acknowledges_a_retained_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        Answer::Lines(vec![proposed_line(request)])
    });
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    let result = remove(&mut connection, team_id(0), false, &mut out).await;

    assert_acknowledged(result, &out);
}

/// The accept command acknowledges the proposal the daemon retained instead of naming the team it closed.
#[tokio::test]
async fn the_accept_command_acknowledges_a_retained_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        Answer::Lines(vec![proposed_line(request)])
    });
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    let result = accept(&mut connection, team_id(0), &mut out).await;

    assert_acknowledged(result, &out);
}

/// The add command acknowledges the proposal the daemon retained instead of naming the agent that joined.
#[tokio::test]
async fn the_add_command_acknowledges_a_retained_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = negotiated_daemon(&dir, |_request| proposed());
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    let result = add(&mut connection, round(), agent(), &mut out).await;

    assert_acknowledged(result, &out);
}

/// The swap command acknowledges the proposal the daemon retained instead of naming the agent that took the task.
#[tokio::test]
async fn the_swap_command_acknowledges_a_retained_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = negotiated_daemon(&dir, |request| match &request.command {
        Command::Show(_) => Reply::Task {
            team: team_id(0),
            role: Role::Solo,
            member: Box::new(member(1, normal("claude-1"))),
        },
        _ => proposed(),
    });
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    let result = swap(&mut connection, task(1), agent(), &mut out).await;

    assert_acknowledged(result, &out);
}
