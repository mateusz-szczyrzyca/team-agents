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

/// Seeds one team and one run, with no row and no usage.
fn seed_single_run(path: &std::path::Path) {
    let mut db = HistoryDb::open(path, MaxTextBytes::default()).expect("the history opens");
    let records = vec![
        Record::Team(Box::new(TeamStart {
            team: team(),
            at: at(0),
            repo: "example".to_owned(),
            base_branch: "main".parse().expect("a literal branch is valid"),
            merge: agent_core::state::MergeMode::NoMerge,
            task_list: String::new(),
            plan: Vec::new(),
        })),
        Record::Run(Box::new(RunStart {
            run: run(1),
            team: team(),
            task: task(),
            at: at(1),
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
        })),
    ];
    db.write(&records).expect("the run is written");
}

#[test]
fn filled_covered_steps_leave_room_for_the_usage_of_their_run_and_continue() {
    use agent_core::cli::RunUsage;
    use agent_core::protocol::HistoryWindow;
    use agent_runtime::history::RunUsageRecord;

    use super::{CONTINUATION_BYTES, MAX_HISTORY_ANSWER_BYTES};

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    seed_single_run(&path);
    let query = HistoryQuery {
        window: HistoryWindow::Newest { limit: 0 },
        task: Some(task()),
        steps: Some(BTreeMap::new()),
        ..HistoryQuery::default()
    };
    let probe = read(&path, &query).expect("the run reads without steps");
    let run_len = match probe {
        Reply::History { runs, .. } => runs
            .iter()
            .map(|run| serde_json::to_string(run).expect("a run encodes").len())
            .sum::<usize>(),
        other => panic!("a history reply: {other:?}"),
    };
    let limit = MAX_HISTORY_ANSWER_BYTES - CONTINUATION_BYTES;
    let mut used = 128 + run_len;
    let mut number = 1u32;
    let mut records = Vec::new();
    while limit - used > 1_500_000 {
        let step = Step {
            run: run(1),
            number: NonZeroU32::new(number).expect("a step number starts at one"),
            at: at(2 + number),
            event: ActivityEvent::Command("s".repeat(1_000_000)),
        };
        let len = serde_json::to_string(&step).expect("a step encodes").len();
        used += len + usize::from(!records.is_empty());
        records.push(Record::Step(Box::new(step)));
        number += 1;
    }
    let empty = Step {
        run: run(1),
        number: NonZeroU32::new(number).expect("a step number starts at one"),
        at: at(2 + number),
        event: ActivityEvent::Command(String::new()),
    };
    let overhead = serde_json::to_string(&empty).expect("a step encodes").len();
    let sep = usize::from(!records.is_empty());
    let final_len = limit - used - 50 - sep;
    assert!(final_len > overhead, "the filler step has a positive text length");
    let filler = Step {
        run: run(1),
        number: NonZeroU32::new(number).expect("a step number starts at one"),
        at: at(2 + number),
        event: ActivityEvent::Command("f".repeat(final_len - overhead)),
    };
    assert_eq!(serde_json::to_string(&filler).expect("a step encodes").len(), final_len);
    used += final_len + sep;
    records.push(Record::Step(Box::new(filler)));
    let next = Step {
        run: run(1),
        number: NonZeroU32::new(number + 1).expect("a step number starts at one"),
        at: at(3 + number),
        event: ActivityEvent::Command("n".to_owned()),
    };
    assert!(
        used + serde_json::to_string(&next).expect("a step encodes").len() + 1 > limit,
        "the next step does not fit the fifty bytes left"
    );
    let limit_text = MaxTextBytes::new(8 << 20).expect("8 MiB is a valid text limit");
    let mut db = HistoryDb::open(&path, limit_text).expect("the history opens");
    db.write(&records).expect("the steps are written");
    db.write_usage(&[RunUsageRecord {
        run: run(1),
        usage: RunUsage {
            first_context: Some(10),
            last_context: Some(20),
            tokens_written: Some(30),
            cost_usd: Some(0.5),
        },
    }])
    .expect("the usage is written");

    let reply = read(&path, &query).unwrap_or_else(|error| panic!("the page must not be refused: {error:?}"));
    let encoded = serde_json::to_string(&reply).expect("the reply encodes").len();
    let (runs, steps, usage, continuation) = match reply {
        Reply::History {
            runs,
            steps,
            usage,
            continuation,
            ..
        } => (runs, steps, usage, continuation),
        other => panic!("a history reply: {other:?}"),
    };

    assert!(encoded < 4 << 20, "the answer stays within the budget: {encoded}");
    assert!(continuation.is_some(), "the next step is named by a continuation");
    assert_eq!(runs.len(), 1, "the run whose usage was reserved is returned");
    assert!(!steps.is_empty(), "the steps that fit are returned");
    assert_eq!(usage.len(), 1, "the usage of the returned run is returned");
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

fn seed_prompt_rows(path: &std::path::Path, count: u32, prompt_bytes: usize) {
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
    let logs: Vec<LogRecord> = (2..=count)
        .map(|number| LogRecord {
            at: at(number),
            module: "test".to_owned(),
            event: LogEvent::TaskStatusChanged,
            team: Some(LogTeamScope::new(team(), [round()])),
            task: Some(LogTaskScope::new(task(), Some(run(number)))),
            message: format!("row {number}"),
            fields: BTreeMap::new(),
            cut: Cut::default(),
        })
        .collect();
    db.write_logs(&logs).expect("the rows are written");
}

fn seed_prompt_runs_with_rows(path: &std::path::Path, count: u32, prompt_bytes: usize, rows: &[(u32, String)]) {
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
    let logs: Vec<LogRecord> = rows
        .iter()
        .enumerate()
        .map(|(index, (number, message))| LogRecord {
            at: at(10 + u32::try_from(index).expect("the row index fits")),
            module: "test".to_owned(),
            event: LogEvent::TaskStatusChanged,
            team: Some(LogTeamScope::new(team(), [round()])),
            task: Some(LogTaskScope::new(task(), Some(run(*number)))),
            message: message.clone(),
            fields: BTreeMap::new(),
            cut: Cut::default(),
        })
        .collect();
    db.write_logs(&logs).expect("the rows are written");
}

#[test]
fn interleaved_row_only_runs_advance_until_no_continuation_remains() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let message = "m".repeat(1_000_000);
    seed_prompt_runs_with_rows(
        &path,
        2,
        900_000,
        &[(1, message.clone()), (2, message.clone()), (1, message)],
    );
    let mut after = None;
    let mut served = Vec::new();
    let mut pages = 0;
    loop {
        let reply = read(
            &path,
            &HistoryQuery {
                task: Some(task()),
                steps: None,
                after: after.clone(),
                window: agent_core::protocol::HistoryWindow::Newest { limit: 3 },
                ..HistoryQuery::default()
            },
        )
        .expect("the page reads");
        let (runs, next) = match reply {
            Reply::History { runs, continuation, .. } => (runs, continuation),
            other => panic!("a history reply: {other:?}"),
        };
        served.extend(runs.into_iter().map(|run| run.start.run));
        pages += 1;
        match next {
            Some(run) => after = Some(run),
            None => break,
        }
        assert!(pages < 5, "the continuation advances within a few pages: {after:?}");
    }
    assert!(served.contains(&run(1)), "run 1 is served: {served:?}");
    assert!(served.contains(&run(2)), "run 2 is served: {served:?}");
}

#[test]
fn row_only_runs_resume_monotonically_across_interleaved_waves() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let rows: Vec<(u32, String)> = [1, 2, 3, 4, 5, 2, 4, 1, 3, 5]
        .into_iter()
        .map(|number| (number, format!("row of run {number}")))
        .collect();
    seed_prompt_runs_with_rows(&path, 5, 900_000, &rows);
    let mut after = None;
    let mut served = std::collections::BTreeSet::new();
    let mut pages = 0;
    loop {
        let reply = read(
            &path,
            &HistoryQuery {
                task: Some(task()),
                steps: None,
                after: after.clone(),
                window: agent_core::protocol::HistoryWindow::Newest { limit: 10 },
                ..HistoryQuery::default()
            },
        )
        .expect("the page reads");
        let (runs, next) = match reply {
            Reply::History { runs, continuation, .. } => (runs, continuation),
            other => panic!("a history reply: {other:?}"),
        };
        served.extend(runs.into_iter().map(|run| run.start.run));
        pages += 1;
        match next {
            Some(run) => {
                assert_ne!(Some(&run), after.as_ref(), "the continuation advances at run {run}");
                after = Some(run);
            }
            None => break,
        }
        assert!(pages < 6, "the pages reach the end within the run count: {after:?}");
    }
    assert_eq!(served.len(), 5, "every run is served: {served:?}");
    assert!(pages <= 3, "the rows do not restart earlier runs: {pages} pages");
}

#[test]
fn row_only_runs_stay_within_the_answer_budget_and_continue() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    seed_prompt_rows(&path, 6, 900_000);
    for steps in [None, Some(BTreeMap::new())] {
        let query = HistoryQuery {
            task: Some(task()),
            steps,
            ..HistoryQuery::newest(6)
        };
        let reply = read(&path, &query).unwrap_or_else(|error| panic!("{query:?} is refused: {error:?}"));
        let (rows, runs, continuation) = match reply {
            Reply::History {
                rows,
                runs,
                continuation,
                ..
            } => (rows, runs, continuation),
            other => panic!("a history reply: {other:?}"),
        };
        assert_eq!(rows.len(), 5, "{query:?} keeps its rows");
        assert!(runs.len() < 6, "{query:?} loaded {} runs", runs.len());
        assert!(continuation.is_some(), "{query:?} names the next page");
        let encoded: usize = runs
            .iter()
            .map(|run| serde_json::to_string(run).expect("a run encodes").len())
            .sum::<usize>()
            + rows
                .iter()
                .map(|row| serde_json::to_string(row).expect("a row encodes").len())
                .sum::<usize>();
        assert!(encoded < 4 << 20, "{query:?} stays within the answer budget: {encoded}");
    }
}

fn seed_oversized_run_then_steps(path: &std::path::Path) {
    let limit = MaxTextBytes::new(3 << 20).expect("3 MiB is a valid text limit");
    let mut db = HistoryDb::open(path, limit).expect("the history opens");
    let records = vec![
        Record::Team(Box::new(TeamStart {
            team: team(),
            at: at(0),
            repo: "example".to_owned(),
            base_branch: "main".parse().expect("a literal branch is valid"),
            merge: agent_core::state::MergeMode::NoMerge,
            task_list: String::new(),
            plan: Vec::new(),
        })),
        Record::Run(Box::new(RunStart {
            run: run(1),
            team: team(),
            task: task(),
            at: at(1),
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: vec![round()],
            why: RunWhy::FirstRun,
            prompt: "p".repeat(3_000_000),
            worktree: "/home/example/worktrees/example/task"
                .parse()
                .expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        })),
        Record::RunEnd(Box::new(RunEndRecord {
            run: run(1),
            at: at(2),
            end: RunEnd::NoStatus { exit_code: None },
            final_message: Some("f".repeat(3_000_000)),
        })),
        Record::Run(Box::new(RunStart {
            run: run(2),
            team: team(),
            task: task(),
            at: at(3),
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: vec![round()],
            why: RunWhy::FirstRun,
            prompt: "small".to_owned(),
            worktree: "/home/example/worktrees/example/task"
                .parse()
                .expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        })),
        Record::Step(Box::new(Step {
            run: run(2),
            number: NonZeroU32::new(1).expect("a step number starts at one"),
            at: at(3),
            event: ActivityEvent::Command("second run step".to_owned()),
        })),
    ];
    db.write(&records).expect("the runs are written");
}

#[test]
fn an_oversized_covered_run_continues_to_the_next_runs_steps() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    seed_oversized_run_then_steps(&path);
    let mut after = None;
    let mut cursors = BTreeMap::new();
    let mut steps = Vec::new();
    let mut pages = 0;
    loop {
        let query = HistoryQuery {
            task: Some(task()),
            steps: Some(cursors.clone()),
            after: after.clone(),
            ..HistoryQuery::newest(10)
        };
        let reply = read(&path, &query).unwrap_or_else(|error| panic!("{query:?} is refused: {error:?}"));
        let (batch, next) = match reply {
            Reply::History {
                steps, continuation, ..
            } => (steps, continuation),
            other => panic!("a history reply: {other:?}"),
        };
        pages += 1;
        cursors.extend(batch.iter().map(|step| (step.run.clone(), step.number.get())));
        steps.extend(batch);
        match next {
            Some(run) => {
                assert_ne!(Some(&run), after.as_ref(), "the continuation advances past the cut run");
                after = Some(run);
            }
            None => break,
        }
        assert!(pages < 5, "the pages advance to the end");
    }
    assert!(
        steps.iter().any(|step| step.run == run(2)),
        "the steps of the run after the oversized one come back: {steps:?}"
    );
}
