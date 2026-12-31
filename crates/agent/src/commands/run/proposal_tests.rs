//! Proposal acknowledgement tests for `run::start`.

use std::path::PathBuf;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::protocol::{Command, Frame, Reply, Response, RunRequest};
use agent_core::state::{MergeMode, TaskListText};
use agent_runtime::store::Home;

use super::*;
use crate::testing::{Answer, FakeDaemon};

/// A temporary home directory with no configuration.
fn empty_home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    Home::new(&AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap())
}

/// Constructs a minimal RunRequest without needing git or CLI setup.
fn run_request() -> RunRequest {
    RunRequest {
        allow_unpushed_base: false,
        repo: "team-agents".parse().unwrap(),
        checkout: "/home/dev/projects/team-agents".parse().unwrap(),
        agents: AgentList::try_from(vec![AgentName::from_str("claude-1").unwrap()]).unwrap(),
        task_list: TaskListText::new("Brief.\n\n1. First\n[ ] 1.1 One\n".to_owned()).unwrap(),
        coordinator: None,
        merge: MergeMode::Autopilot,
    }
}

#[tokio::test]
async fn start_proposes_and_waits_for_agreement() {
    let daemon = FakeDaemon::serve(&PathBuf::from("/tmp/fake-daemon.sock"), |request| {
        assert_eq!(request.command, Command::Run(run_request()));
        Answer::Lines(vec![
            Frame::Response(Response::ok(
                request.id,
                Reply::Proposed {
                    id: "P-1".parse().unwrap(),
                },
            ))
            .to_line()
            .unwrap(),
        ])
    });

    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    let request = run_request();
    start(&mut connection, &empty_home(), request, &mut out).await.unwrap();

    assert_eq!(String::from_utf8(out).unwrap(), "proposed P-1, waits for agreement\n");
}
