//! The work bound and bounded pages of daemon history answers.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use agent_core::cli::ActivityEvent;
use agent_core::history::{AgentIdentity, Cut, MaxTextBytes, Record, RunEndRecord, RunStart, RunWhy, Step, TeamStart};
use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::log::{LogEvent, LogRecord, LogTaskScope, LogTeamScope};
use agent_core::protocol::{Failure, FailureKind, HistoryQuery, Reply};
use agent_core::state::{RunEnd, Timestamp};
use agent_runtime::history::{HistoryDb, Store};

use super::{Cancel, HistoryWork, MAX_HISTORY_RUNS, MAX_HISTORY_STEPS, MAX_HISTORY_WORK, failure, read_reply};

fn at(second: u32) -> Timestamp {
    let total = 12 * 3600 + 50 * 60 + second;
    format!(
        "2026-11-21T{:02}:{:02}:{:02}Z",
        total / 3600,
        (total % 3600) / 60,
        total % 60
    )
    .parse()
    .expect("a literal time is valid")
}

fn team() -> TeamId {
    "team-20261121-132909-4qem".parse().expect("a literal id is valid")
}

fn round() -> RoundId {
    "round-20261121-132909-q1w2".parse().expect("a literal id is valid")
}

fn task() -> TaskId {
    "task-20261121-132909-0001".parse().expect("a literal id is valid")
}

fn run(number: u32) -> RunId {
    format!("run-20261121-132909-{number:04}")
        .parse()
        .expect("a literal id is valid")
}

fn seed_runs(path: &std::path::Path, count: u32, steps_per_run: u32) -> Vec<Record> {
    let mut db = HistoryDb::open(path, MaxTextBytes::default()).expect("the history opens");
    let mut records = vec![Record::Team(Box::new(TeamStart {
        team: team(),
        at: at(0),
        repo: "example".to_owned(),
        base_branch: "main".parse().expect("a literal branch is valid"),
        merge: agent_core::state::MergeMode::NoMerge,
        task_list: String::new(),
        plan: Vec::new(),
    }))];
    for number in 1..=count {
        records.push(Record::Run(Box::new(RunStart {
            run: run(number),
            team: team(),
            task: task(),
            at: at(number),
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: vec![round()],
            why: RunWhy::FirstRun,
            prompt: "a prompt".to_owned(),
            worktree: "/home/example/worktrees/example/task"
                .parse()
                .expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        })));
        for step in 1..=steps_per_run {
            records.push(Record::Step(Box::new(Step {
                run: run(number),
                number: NonZeroU32::new(step).expect("a step number starts at one"),
                at: at(number),
                event: ActivityEvent::Command(format!("step {number}.{step}")),
            })));
        }
    }
    db.write(&records).expect("the runs are written");
    db.write_logs(&[LogRecord {
        at: at(count + 1),
        module: "test".to_owned(),
        event: LogEvent::TaskStatusChanged,
        team: Some(LogTeamScope::new(team(), [round()])),
        task: Some(LogTaskScope::new(task(), Some(run(1)))),
        message: "ordinary row".to_owned(),
        fields: BTreeMap::new(),
        cut: Cut::default(),
    }])
    .expect("the row is written");
    records
}

fn seed_prompt_runs(path: &std::path::Path, count: u32, prompt_bytes: usize) {
    let mut db = HistoryDb::open(path, MaxTextBytes::default()).expect("the history opens");
    let mut records = vec![Record::Team(Box::new(TeamStart {
        team: team(),
        at: at(0),
        repo: "example".to_owned(),
        base_branch: "main".parse().expect("a literal branch is valid"),
        merge: agent_core::state::MergeMode::NoMerge,
        task_list: String::new(),
        plan: Vec::new(),
    }))];
    let prompt = "p".repeat(prompt_bytes);
    for number in 1..=count {
        records.push(Record::Run(Box::new(RunStart {
            run: run(number),
            team: team(),
            task: task(),
            at: at(number),
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: vec![round()],
            why: RunWhy::FirstRun,
            prompt: prompt.clone(),
            worktree: "/home/example/worktrees/example/task"
                .parse()
                .expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        })));
    }
    db.write(&records).expect("the runs are written");
    db.write_logs(&[LogRecord {
        at: at(count + 1),
        module: "test".to_owned(),
        event: LogEvent::TaskStatusChanged,
        team: Some(LogTeamScope::new(team(), [round()])),
        task: Some(LogTaskScope::new(task(), Some(run(1)))),
        message: "ordinary row".to_owned(),
        fields: BTreeMap::new(),
        cut: Cut::default(),
    }])
    .expect("the row is written");
}

fn step_query(steps: Option<BTreeMap<RunId, u32>>) -> HistoryQuery {
    HistoryQuery {
        task: Some(task()),
        steps,
        ..HistoryQuery::newest(10)
    }
}

fn read(path: &std::path::Path, query: &HistoryQuery) -> Result<Reply, Failure> {
    read_reply(path, query, &Cancel::default())
}

async fn eventually_ok(work: &HistoryWork) -> u32 {
    for _ in 0..16 {
        if let Ok(value) = work.run(|_| Ok(1_u32)).await {
            return value;
        }
    }
    panic!("the history work permits did not return");
}

#[tokio::test]
async fn history_work_bounds_blocking_jobs_and_keeps_their_permits_after_cancel() {
    let work = HistoryWork::new(MAX_HISTORY_WORK, Duration::from_millis(50), Duration::from_millis(20));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = Vec::new();
    for _ in 0..MAX_HISTORY_WORK {
        let work = work.clone();
        let gate = Arc::clone(&gate);
        let started = started_tx.clone();
        let done = done_tx.clone();
        tasks.push(tokio::spawn(async move {
            work.run(move |cancel| {
                started.send(()).expect("the test listens");
                let (lock, wake) = &*gate;
                let mut released = lock.lock().expect("the gate opens");
                while !*released {
                    released = wake.wait(released).expect("the gate opens");
                }
                done.send(cancel.is_cancelled()).expect("the test listens");
                Ok(7_u32)
            })
            .await
        }));
    }
    for _ in 0..MAX_HISTORY_WORK {
        started_rx.recv().await.expect("every job starts");
    }
    let aborted = tasks.remove(0);
    aborted.abort();
    assert!(aborted.await.expect_err("the first task is aborted").is_cancelled());
    let refused = tokio::time::timeout(Duration::from_secs(5), work.run(|_| Ok(1_u32)))
        .await
        .unwrap_or_else(|_| Err(failure(FailureKind::Internal, "admission waited past its bound")));
    {
        let (lock, wake) = &*gate;
        *lock.lock().expect("the gate opens") = true;
        wake.notify_all();
    }
    let mut cancelled = Vec::new();
    for _ in 0..MAX_HISTORY_WORK {
        cancelled.push(done_rx.recv().await.expect("every job sees the release"));
    }
    for task in tasks {
        drop(task.await);
    }
    assert!(
        matches!(
            refused,
            Err(Failure {
                kind: FailureKind::Refused,
                ..
            })
        ),
        "the work above the bound is refused: {refused:?}"
    );
    assert!(
        cancelled.iter().any(|value| *value),
        "the aborted job is cancelled: {cancelled:?}"
    );
    assert_eq!(
        eventually_ok(&work).await,
        1,
        "the permits return after the blocking jobs finish"
    );
}

#[tokio::test]
async fn history_work_stops_a_blocking_job_at_its_time_budget() {
    let work = HistoryWork::new(MAX_HISTORY_WORK, Duration::from_millis(30), Duration::from_millis(20));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel();
    let task_gate = Arc::clone(&gate);
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        work.run(move |cancel| {
            let (lock, wake) = &*task_gate;
            let mut released = lock.lock().expect("the gate opens");
            while !*released {
                released = wake.wait(released).expect("the gate opens");
            }
            done_tx.send(cancel.is_cancelled()).expect("the test listens");
            Ok(7_u32)
        }),
    )
    .await
    .unwrap_or_else(|_| {
        Err(failure(
            FailureKind::Internal,
            "the job did not stop at its execution budget",
        ))
    });
    {
        let (lock, wake) = &*gate;
        *lock.lock().expect("the gate opens") = true;
        wake.notify_all();
    }
    let cancelled = done_rx.recv().await.expect("the job sees the release");
    assert!(
        matches!(
            result,
            Err(Failure {
                kind: FailureKind::Refused,
                ..
            })
        ),
        "the job is stopped at its budget: {result:?}"
    );
    assert!(cancelled, "the timed out job is cancelled");
    assert_eq!(eventually_ok(&work).await, 1, "the stopped job returns its permit");
}

#[test]
fn a_small_scoped_query_keeps_its_rows_runs_steps_and_usage() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    seed_runs(&path, 2, 1);
    let reply = read(&path, &step_query(Some(BTreeMap::new()))).expect("the query reads");
    let (rows, runs, steps, usage, continuation) = match reply {
        Reply::History {
            rows,
            runs,
            steps,
            usage,
            continuation,
        } => (rows, runs, steps, usage, continuation),
        other => panic!("a history reply: {other:?}"),
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(runs.len(), 2);
    assert!(
        runs.iter()
            .all(|run| run.covered == agent_core::protocol::Coverage::Covered)
    );
    assert_eq!(steps.len(), 2);
    assert!(usage.is_empty());
    assert_eq!(continuation, None);
}

#[test]
fn a_run_page_is_bounded_and_returns_the_first_run_of_the_next_page() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let count = u32::try_from(MAX_HISTORY_RUNS.get()).expect("the bound fits") + 3;
    seed_runs(&path, count, 1);
    let first = read(&path, &step_query(Some(BTreeMap::new()))).expect("the page reads");
    let (runs, steps, continuation) = match first {
        Reply::History {
            runs,
            steps,
            continuation,
            ..
        } => (runs, steps, continuation),
        other => panic!("a history reply: {other:?}"),
    };
    assert_eq!(runs.len(), MAX_HISTORY_RUNS.get(), "the page holds only the run bound");
    assert_eq!(steps.len(), MAX_HISTORY_RUNS.get());
    let next = run(u32::try_from(MAX_HISTORY_RUNS.get()).expect("the bound fits") + 1);
    assert_eq!(continuation, Some(next.clone()), "the next page starts after the bound");

    let mut cursors = BTreeMap::new();
    for step in &steps {
        cursors.insert(step.run.clone(), step.number.get());
    }
    let second_query = HistoryQuery {
        after: continuation,
        ..step_query(Some(cursors))
    };
    let second = read(&path, &second_query).expect("the second page reads");
    let (runs, continuation) = match second {
        Reply::History { runs, continuation, .. } => (runs, continuation),
        other => panic!("a history reply: {other:?}"),
    };
    assert_eq!(
        runs.iter()
            .filter(|run| run.covered == agent_core::protocol::Coverage::Covered)
            .count(),
        3,
        "the page holds the three remaining covered runs"
    );
    assert_eq!(continuation, None, "the query spans the last run");
}

#[test]
fn lowering_the_row_limit_or_supplying_step_cursors_keeps_the_run_page_bounded() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let bound = u32::try_from(MAX_HISTORY_RUNS.get()).expect("the bound fits");
    seed_runs(&path, bound * 2, 1);
    let mut cursors = BTreeMap::new();
    for number in 1..=bound * 2 {
        cursors.insert(run(number), u32::MAX);
    }
    for query in [
        step_query(Some(BTreeMap::new())),
        HistoryQuery {
            window: agent_core::protocol::HistoryWindow::Newest { limit: 0 },
            ..step_query(Some(cursors.clone()))
        },
        HistoryQuery {
            window: agent_core::protocol::HistoryWindow::Newest { limit: 1 },
            ..step_query(Some(cursors))
        },
    ] {
        let reply = read(&path, &query).expect("the page reads");
        let (runs, continuation) = match reply {
            Reply::History { runs, continuation, .. } => (runs, continuation),
            other => panic!("a history reply: {other:?}"),
        };
        assert!(
            runs.len() <= MAX_HISTORY_RUNS.get(),
            "{query:?} loaded {} runs",
            runs.len()
        );
        assert!(continuation.is_some(), "{query:?} names the next page");
    }
}

#[test]
fn a_step_page_that_hits_the_step_bound_continues_at_the_cut_run() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let steps_per_run = u32::try_from(MAX_HISTORY_STEPS).expect("the bound fits") + 2;
    seed_runs(&path, 2, steps_per_run);
    let first = read(&path, &step_query(Some(BTreeMap::new()))).expect("the page reads");
    let (runs, steps, continuation) = match first {
        Reply::History {
            runs,
            steps,
            continuation,
            ..
        } => (runs, steps, continuation),
        other => panic!("a history reply: {other:?}"),
    };
    assert_eq!(steps.len(), MAX_HISTORY_STEPS);
    assert_eq!(runs.len(), 1, "the answer stops adding runs at the step bound");
    assert_eq!(continuation, Some(run(1)), "the cut run is resumed by the next page");
    let mut cursors = BTreeMap::new();
    for step in &steps {
        cursors.insert(step.run.clone(), step.number.get());
    }
    let second = read(
        &path,
        &HistoryQuery {
            after: continuation,
            ..step_query(Some(cursors.clone()))
        },
    )
    .expect("the continuation reads");
    let (runs, steps, continuation) = match second {
        Reply::History {
            runs,
            steps,
            continuation,
            ..
        } => (runs, steps, continuation),
        other => panic!("a history reply: {other:?}"),
    };
    assert_eq!(steps.len(), MAX_HISTORY_STEPS);
    assert_eq!(runs.len(), 2);
    assert_eq!(continuation, Some(run(2)), "the second run is cut at the step bound");
    for step in &steps {
        cursors.insert(step.run.clone(), step.number.get());
    }
    let third = read(
        &path,
        &HistoryQuery {
            after: continuation,
            ..step_query(Some(cursors))
        },
    )
    .expect("the last page reads");
    let (runs, steps, continuation) = match third {
        Reply::History {
            runs,
            steps,
            continuation,
            ..
        } => (runs, steps, continuation),
        other => panic!("a history reply: {other:?}"),
    };
    let bound = u32::try_from(MAX_HISTORY_STEPS).expect("the bound fits");
    let first_left = steps_per_run - bound;
    assert_eq!(
        u32::try_from(steps.len()).expect("the count fits"),
        steps_per_run - (bound - first_left),
        "the last page carries what the second run had left after the second page"
    );
    assert_eq!(
        runs.iter()
            .filter(|run| run.covered == agent_core::protocol::Coverage::Covered)
            .count(),
        1
    );
    assert_eq!(continuation, None);
}

#[test]
fn a_cancelled_read_stops_before_touching_the_history() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    seed_runs(&path, 1, 1);
    let cancel = Cancel::default();
    cancel.cancel();
    let result = read_reply(&path, &step_query(Some(BTreeMap::new())), &cancel);
    assert!(
        matches!(
            result,
            Err(Failure {
                kind: FailureKind::Refused,
                ..
            })
        ),
        "a cancelled read is refused: {result:?}"
    );
}

#[test]
fn a_history_answer_over_its_byte_budget_is_refused_while_it_is_built() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    let message = "x".repeat(1_000_000);
    let records: Vec<LogRecord> = (0..5)
        .map(|index| LogRecord {
            at: at(10 + index),
            module: "test".to_owned(),
            event: LogEvent::TaskStatusChanged,
            team: None,
            task: Some(LogTaskScope::new(task(), None)),
            message: message.clone(),
            fields: BTreeMap::new(),
            cut: Cut::default(),
        })
        .collect();
    db.write_logs(&records).expect("the rows are written");
    let result = read(
        &path,
        &HistoryQuery {
            task: Some(task()),
            ..HistoryQuery::newest(10)
        },
    );
    match result {
        Err(error) => {
            assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
            assert!(error.message.contains("exceeds"), "{error:?}");
        }
        Ok(_) => panic!("five megabyte rows cannot fit the answer budget"),
    }
}

#[test]
fn large_run_metadata_pages_within_the_answer_budget_and_continues() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let total = 6;
    seed_prompt_runs(&path, total, 900_000);
    let first = read(
        &path,
        &HistoryQuery {
            window: agent_core::protocol::HistoryWindow::Newest { limit: 0 },
            ..step_query(Some(BTreeMap::new()))
        },
    )
    .expect("the bounded page reads");
    let (runs, continuation) = match first {
        Reply::History { runs, continuation, .. } => (runs, continuation),
        other => panic!("a history reply: {other:?}"),
    };
    let loaded = u32::try_from(runs.len()).expect("the count fits");
    assert!(
        loaded >= 1 && loaded < total,
        "the page stops at the byte budget: {loaded} runs"
    );
    assert!(
        runs.iter()
            .all(|run| run.covered == agent_core::protocol::Coverage::Covered)
    );
    assert_eq!(runs.last().map(|run| run.start.run.clone()), Some(run(loaded)));
    assert_eq!(
        continuation,
        Some(run(loaded + 1)),
        "the page continues at the first unloaded run"
    );
    let encoded: usize = runs
        .iter()
        .map(|run| serde_json::to_string(run).expect("a run encodes").len())
        .sum();
    assert!(encoded < 4 << 20, "the loaded metadata stays within the answer budget");
    let mut cursors = BTreeMap::new();
    for number in 1..=total {
        cursors.insert(run(number), u32::MAX);
    }
    for query in [
        HistoryQuery {
            window: agent_core::protocol::HistoryWindow::Newest { limit: 1 },
            ..step_query(Some(cursors.clone()))
        },
        step_query(Some(cursors)),
    ] {
        let reply = read(&path, &query).expect("the bounded page reads");
        let (runs, continuation) = match reply {
            Reply::History { runs, continuation, .. } => (runs, continuation),
            other => panic!("a history reply: {other:?}"),
        };
        assert!(runs.len() < total as usize, "{query:?} loaded {} runs", runs.len());
        assert!(continuation.is_some(), "{query:?} names the next page");
    }
}

#[test]
fn a_bad_run_beyond_the_metadata_budget_is_not_decoded() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    seed_prompt_runs(&path, 6, 900_000);
    let connection = rusqlite::Connection::open(&path).expect("the history opens");
    connection
        .execute("UPDATE runs SET at = 'not-a-time' WHERE run = ?1", [run(6).to_string()])
        .expect("the last run is made invalid");
    drop(connection);
    let reply = read(
        &path,
        &HistoryQuery {
            window: agent_core::protocol::HistoryWindow::Newest { limit: 0 },
            ..step_query(Some(BTreeMap::new()))
        },
    )
    .expect("only the budgeted page is decoded");
    let (runs, continuation) = match reply {
        Reply::History { runs, continuation, .. } => (runs, continuation),
        other => panic!("a history reply: {other:?}"),
    };
    assert!(runs.len() < 6, "the page does not load the whole scope");
    assert!(continuation.is_some(), "the page names the next run");
}
