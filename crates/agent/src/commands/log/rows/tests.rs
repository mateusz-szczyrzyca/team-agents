//! The daemon's history answers, including a continuation that stalls.

use std::collections::BTreeMap;

use agent_core::ids::RunId;
use agent_core::local_time::Zone;
use agent_core::protocol::{Command, Frame, Reply, Response};
use agent_core::story::{PromptView, StepView, StoryOptions};

use super::{LogZones, RowArgs, Scope};
use crate::commands::log::{Format, LogError};
use crate::testing::{Answer, FakeDaemon};

/// The run the fake daemon stalls at.
fn run() -> RunId {
    "run-20261121-132909-0001".parse().expect("a literal id is valid")
}

#[tokio::test]
async fn a_stalled_daemon_step_continuation_reports_the_run_it_cut_at() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let socket = dir.path().join("agent.sock");
    let cut = run();
    let answer_run = cut.clone();
    let daemon = FakeDaemon::serve(&socket, move |request| {
        let reply = match &request.command {
            Command::History(request) if request.query.steps.is_some() => Reply::History {
                rows: Vec::new(),
                runs: Vec::new(),
                steps: Vec::new(),
                usage: BTreeMap::new(),
                continuation: Some(answer_run.clone()),
            },
            Command::History(_) => Reply::History {
                rows: Vec::new(),
                runs: Vec::new(),
                steps: Vec::new(),
                usage: BTreeMap::new(),
                continuation: None,
            },
            other => panic!("unexpected command {other:?}"),
        };
        Answer::Lines(vec![
            Frame::Response(Response::ok(request.id, reply))
                .to_line()
                .expect("the reply encodes"),
        ])
    });
    let socket = daemon.socket().to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        let args = RowArgs {
            follow: false,
            grep: None,
            stats: false,
            task: Some("task-20261121-132909-0001".parse().expect("a literal id is valid")),
            run: None,
            agent: None,
            level: None,
            event: None,
            supervisor: None,
            since: None,
            until: None,
            limit: Some(10),
            show: None,
        };
        let format = Format::Text(StoryOptions {
            prompts: PromptView::Preview,
            steps: StepView::Listed,
        });
        let zones = LogZones {
            input: Zone::Utc,
            output: Zone::Utc,
        };
        let mut out = Vec::new();
        let result = args.print_daemon(
            &socket,
            Scope {
                round: None,
                team: None,
            },
            format,
            zones,
            &mut out,
            None,
        );
        (result, out)
    })
    .await
    .expect("the blocking task ends");

    assert!(
        matches!(&result.0, Err(LogError::HistoryCut(stalled)) if *stalled == cut),
        "a stalled continuation reports its run: {:?}",
        result.0
    );
    assert!(result.1.is_empty(), "nothing is printed for a cut step page");
}

#[tokio::test]
async fn a_stalled_daemon_row_continuation_reports_the_run_it_cut_at() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let socket = dir.path().join("agent.sock");
    let cut = run();
    let answer_run = cut.clone();
    let daemon = FakeDaemon::serve(&socket, move |request| {
        let reply = match &request.command {
            Command::History(request) if request.query.steps.is_none() => Reply::History {
                rows: Vec::new(),
                runs: Vec::new(),
                steps: Vec::new(),
                usage: BTreeMap::new(),
                continuation: Some(answer_run.clone()),
            },
            Command::History(_) => Reply::History {
                rows: Vec::new(),
                runs: Vec::new(),
                steps: Vec::new(),
                usage: BTreeMap::new(),
                continuation: None,
            },
            other => panic!("unexpected command {other:?}"),
        };
        Answer::Lines(vec![
            Frame::Response(Response::ok(request.id, reply))
                .to_line()
                .expect("the reply encodes"),
        ])
    });
    let socket = daemon.socket().to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        let args = RowArgs {
            follow: false,
            grep: None,
            stats: false,
            task: Some("task-20261121-132909-0001".parse().expect("a literal id is valid")),
            run: None,
            agent: None,
            level: None,
            event: None,
            supervisor: None,
            since: None,
            until: None,
            limit: Some(10),
            show: None,
        };
        let format = Format::Text(StoryOptions {
            prompts: PromptView::Preview,
            steps: StepView::Listed,
        });
        let zones = LogZones {
            input: Zone::Utc,
            output: Zone::Utc,
        };
        let mut out = Vec::new();
        let result = args.print_daemon(
            &socket,
            Scope {
                round: None,
                team: None,
            },
            format,
            zones,
            &mut out,
            None,
        );
        (result, out)
    })
    .await
    .expect("the blocking task ends");

    assert!(
        matches!(&result.0, Err(LogError::HistoryCut(stalled)) if *stalled == cut),
        "a stalled continuation reports its run: {:?}",
        result.0
    );
    assert!(result.1.is_empty(), "nothing is printed for a cut row page");
}
