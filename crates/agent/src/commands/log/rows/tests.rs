//! The daemon's history answers, including a continuation that stalls.

use std::collections::BTreeMap;

use agent_core::ids::RunId;
use agent_core::local_time::Zone;
use agent_core::protocol::{Command, Frame, Reply, Response};
use agent_core::story::{PromptView, StepView, StoryOptions};

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_core::log::{HistoryRow, LogEvent, LogLevel};
use agent_core::protocol::HistoryWindow;
use agent_core::state::Timestamp;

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

/// A second run for continuation tests.
fn second_run() -> RunId {
    "run-20261121-132909-0002".parse().expect("a literal id is valid")
}

/// A valid daemon row with `id` and `message`.
fn row(id: i64, message: &str) -> HistoryRow {
    let at: Timestamp = "2026-11-21T12:50:00Z".parse().expect("a literal time is valid");
    HistoryRow {
        id,
        first_at: at,
        at,
        level: LogLevel::Info,
        module: "test".to_owned(),
        event: LogEvent::TaskStatusChanged,
        team: None,
        rounds: Vec::new(),
        task: None,
        run: None,
        message: message.to_owned(),
        fields: BTreeMap::new(),
        count: NonZeroU64::new(1).expect("the first count"),
        cut: String::new(),
    }
}

#[tokio::test]
async fn a_cycling_row_continuation_reports_the_run_it_repeated() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let socket = dir.path().join("agent.sock");
    let first = run();
    let second = second_run();
    let calls = Arc::new(AtomicUsize::new(0));
    let daemon = FakeDaemon::serve(&socket, move |request| {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        if call >= 3 {
            return Answer::Close;
        }
        let next = if call == 0 {
            first.clone()
        } else if call == 1 {
            second.clone()
        } else {
            first.clone()
        };
        let reply = match &request.command {
            Command::History(request) if request.query.steps.is_none() => Reply::History {
                rows: Vec::new(),
                runs: Vec::new(),
                steps: Vec::new(),
                usage: BTreeMap::new(),
                continuation: Some(next),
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
        let format = Format::Json;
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
        matches!(&result.0, Err(LogError::HistoryCut(stalled)) if *stalled == run()),
        "a cycling continuation reports its repeated run: {:?}",
        result.0
    );
    assert!(result.1.is_empty(), "nothing is printed for a cycling row page");
}

#[tokio::test]
async fn a_row_continuation_keeps_the_first_rows_and_pins_their_window() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let socket = dir.path().join("agent.sock");
    let cut = second_run();
    let answer_cut = cut.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let daemon = FakeDaemon::serve(&socket, move |request| {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        let reply = match &request.command {
            Command::History(request) if request.query.steps.is_none() => {
                let (rows, continuation) = if call == 0 {
                    (vec![row(5, "first"), row(7, "last")], Some(answer_cut.clone()))
                } else {
                    (vec![row(4, "shifted")], None)
                };
                Reply::History {
                    rows,
                    runs: Vec::new(),
                    steps: Vec::new(),
                    usage: BTreeMap::new(),
                    continuation,
                }
            }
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
        let format = Format::Json;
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

    assert!(result.0.is_ok(), "the continuation page succeeds: {:?}", result.0);
    let requests = daemon.requests();
    assert_eq!(requests.len(), 2, "one initial request and one continuation");
    let Command::History(second) = &requests[1].command else {
        panic!("a history request: {:?}", requests[1].command);
    };
    assert_eq!(
        second.query.window,
        HistoryWindow::Before { id: 8, limit: 2 },
        "the continuation pins the first page's window"
    );
    assert_eq!(second.query.after, Some(cut), "the continuation resumes at the cut run");
    let text = String::from_utf8(result.1).expect("the output is UTF-8");
    assert!(
        text.contains("\"first\"") && text.contains("\"last\""),
        "the first rows print: {text}"
    );
    assert!(
        !text.contains("shifted"),
        "the continuation rows do not replace the first rows: {text}"
    );
}
