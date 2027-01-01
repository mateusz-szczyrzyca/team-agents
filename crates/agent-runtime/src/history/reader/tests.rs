//! Bounded reads of the runs of a scope.

use std::cell::Cell;

use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy, TeamStart};
use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::state::{MergeMode, Timestamp};

use crate::history::{HistoryDb, LogFilter, ReadError, Reader, Store};

/// Seeds one team with one round, task and run, and returns their IDs.
fn seeded_run(path: &std::path::Path) -> (TeamId, RoundId, TaskId, RunId) {
    let team: TeamId = "team-20261121-132909-4qem".parse().expect("a literal id is valid");
    let round: RoundId = "round-20261121-132909-q1w2".parse().expect("a literal id is valid");
    let task: TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
    let run: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let at: Timestamp = "2026-11-21T12:50:00Z".parse().expect("a literal time is valid");
    let records = vec![
        Record::Team(Box::new(TeamStart {
            team: team.clone(),
            at,
            repo: "example".to_owned(),
            base_branch: "main".parse().expect("a literal branch is valid"),
            merge: MergeMode::NoMerge,
            task_list: "1.1 Do the thing\n".to_owned(),
            plan: Vec::new(),
        })),
        Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: team.clone(),
            task: task.clone(),
            at,
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: vec![round.clone()],
            why: RunWhy::FirstRun,
            prompt: "p".repeat(512),
            worktree: "/home/example/worktrees/example/task"
                .parse()
                .expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        })),
    ];
    let mut db = HistoryDb::open(path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    (team, round, task, run)
}

/// Seeds a team with one run linked to `count` rounds, and returns the team and run.
fn seeded_run_with_rounds(path: &std::path::Path, count: usize) -> (TeamId, RunId) {
    let team: TeamId = "team-20261121-132909-4qem".parse().expect("a literal id is valid");
    let task: TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
    let run: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let at: Timestamp = "2026-11-21T12:50:00Z".parse().expect("a literal time is valid");
    let rounds: Vec<RoundId> = (0..count)
        .map(|index| {
            format!("round-20261121-132909-{index:04x}")
                .parse()
                .expect("a literal id is valid")
        })
        .collect();
    let records = vec![
        Record::Team(Box::new(TeamStart {
            team: team.clone(),
            at,
            repo: "example".to_owned(),
            base_branch: "main".parse().expect("a literal branch is valid"),
            merge: MergeMode::NoMerge,
            task_list: "1.1 Do the thing\n".to_owned(),
            plan: Vec::new(),
        })),
        Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: team.clone(),
            task,
            at,
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds,
            why: RunWhy::FirstRun,
            prompt: "p".repeat(512),
            worktree: "/home/example/worktrees/example/task"
                .parse()
                .expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        })),
    ];
    let mut db = HistoryDb::open(path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    (team, run)
}

/// Seeds a team with two runs, each linked to `count` rounds, and returns their IDs.
fn seeded_two_runs_with_rounds(path: &std::path::Path, count: usize) -> (TeamId, RunId, RunId) {
    let team: TeamId = "team-20261121-132909-4qem".parse().expect("a literal id is valid");
    let task: TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
    let first: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let second: RunId = "run-20261121-132909-0002".parse().expect("a literal id is valid");
    let at: Timestamp = "2026-11-21T12:50:00Z".parse().expect("a literal time is valid");
    let rounds: Vec<RoundId> = (0..count)
        .map(|index| {
            format!("round-20261121-132909-{index:04x}")
                .parse()
                .expect("a literal id is valid")
        })
        .collect();
    let run_start = |run: RunId| {
        Record::Run(Box::new(RunStart {
            run,
            team: team.clone(),
            task: task.clone(),
            at,
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: rounds.clone(),
            why: RunWhy::FirstRun,
            prompt: "p".repeat(512),
            worktree: "/home/example/worktrees/example/task"
                .parse()
                .expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        }))
    };
    let records = vec![
        Record::Team(Box::new(TeamStart {
            team: team.clone(),
            at,
            repo: "example".to_owned(),
            base_branch: "main".parse().expect("a literal branch is valid"),
            merge: MergeMode::NoMerge,
            task_list: "1.1 Do the thing\n".to_owned(),
            plan: Vec::new(),
        })),
        run_start(first.clone()),
        run_start(second.clone()),
    ];
    let mut db = HistoryDb::open(path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    (team, first, second)
}

/// Seeds a team with two runs, both with the given prompt, and returns their IDs.
fn seeded_two_runs(path: &std::path::Path, prompt: String) -> (TeamId, RunId, RunId) {
    let team: TeamId = "team-20261121-132909-4qem".parse().expect("a literal id is valid");
    let round: RoundId = "round-20261121-132909-q1w2".parse().expect("a literal id is valid");
    let task: TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
    let first: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let second: RunId = "run-20261121-132909-0002".parse().expect("a literal id is valid");
    let at: Timestamp = "2026-11-21T12:50:00Z".parse().expect("a literal time is valid");
    let run_start = |run: RunId, prompt: String| {
        Record::Run(Box::new(RunStart {
            run,
            team: team.clone(),
            task: task.clone(),
            at,
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: vec![round.clone()],
            why: RunWhy::FirstRun,
            prompt,
            worktree: "/home/example/worktrees/example/task"
                .parse()
                .expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        }))
    };
    let records = vec![
        Record::Team(Box::new(TeamStart {
            team: team.clone(),
            at,
            repo: "example".to_owned(),
            base_branch: "main".parse().expect("a literal branch is valid"),
            merge: MergeMode::NoMerge,
            task_list: "1.1 Do the thing\n".to_owned(),
            plan: Vec::new(),
        })),
        run_start(first.clone(), prompt),
        run_start(second.clone(), "p".repeat(512)),
    ];
    let mut db = HistoryDb::open(path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    (team, first, second)
}

#[test]
fn runs_within_returns_the_runs_of_the_filter_and_refuses_over_budget_or_cancelled() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let (team, round, task, run) = seeded_run(&path);
    let reader = Reader::open(&path).expect("the history opens");

    let by_team = LogFilter {
        team: Some(team),
        ..LogFilter::default()
    };
    let runs = reader
        .runs_within(&by_team, 1_000_000, &|| false)
        .expect("the run of the team is read");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs.first().expect("one run").start.value.run, run);

    let by_round = LogFilter {
        round: Some(round),
        ..LogFilter::default()
    };
    assert_eq!(
        reader
            .runs_within(&by_round, 1_000_000, &|| false)
            .expect("the run of the round is read")
            .len(),
        1
    );
    let by_task = LogFilter {
        task: Some(task),
        ..LogFilter::default()
    };
    assert_eq!(
        reader
            .runs_within(&by_task, 1_000_000, &|| false)
            .expect("the run of the task is read")
            .len(),
        1
    );

    let error = reader
        .runs_within(&by_team, 1, &|| false)
        .expect_err("the run passes one byte");
    assert!(matches!(error, ReadError::TooLarge { limit: 1 }), "{error:?}");

    let error = reader
        .runs_within(&by_team, 1_000_000, &|| true)
        .expect_err("the read is cancelled");
    assert!(matches!(error, ReadError::Cancelled), "{error:?}");
}

#[test]
fn runs_within_refuses_an_oversized_invalid_utf8_prompt_before_decoding_it() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let (team, _round, _task, run) = seeded_run(&path);
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "UPDATE runs SET prompt = CAST(zeroblob(4999) || X'80' AS TEXT) WHERE run = ?1",
        rusqlite::params![run.as_str()],
    )
    .expect("the prompt is not decodable as a string");
    drop(raw);
    let reader = Reader::open(&path).expect("the history opens");
    let filter = LogFilter {
        team: Some(team),
        ..LogFilter::default()
    };

    let error = reader
        .runs_within(&filter, 2_000, &|| false)
        .expect_err("the prompt passes the budget");

    assert!(matches!(error, ReadError::TooLarge { limit: 2_000 }), "{error:?}");
}

#[test]
fn runs_within_refuses_an_oversized_first_run_before_decoding_it_with_a_later_run() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let (team, first, _second) = seeded_two_runs(&path, "p".repeat(512));
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "UPDATE runs SET prompt = CAST(zeroblob(4999) || X'80' AS TEXT) WHERE run = ?1",
        rusqlite::params![first.as_str()],
    )
    .expect("the prompt is not decodable as a string");
    drop(raw);
    let reader = Reader::open(&path).expect("the history opens");
    let filter = LogFilter {
        team: Some(team),
        ..LogFilter::default()
    };

    let error = reader
        .runs_within(&filter, 2_000, &|| false)
        .expect_err("the first run passes the budget");

    assert!(matches!(error, ReadError::TooLarge { limit: 2_000 }), "{error:?}");
}

#[test]
fn runs_within_refuses_oversized_round_links_before_decoding_them() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let (team, _run) = seeded_run_with_rounds(&path, 3_001);
    let reader = Reader::open(&path).expect("the history opens");
    let filter = LogFilter {
        team: Some(team),
        ..LogFilter::default()
    };

    let error = reader
        .runs_within(&filter, 65_536, &|| false)
        .expect_err("the round links pass the budget");

    assert!(matches!(error, ReadError::TooLarge { limit: 65_536 }), "{error:?}");
}

#[test]
fn runs_within_refuses_two_runs_whose_round_links_pass_the_budget_together_before_decoding() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let (team, first, _second) = seeded_two_runs_with_rounds(&path, 1_000);
    let connection = rusqlite::Connection::open(&path).expect("the history opens");
    connection
        .execute(
            "UPDATE runs SET prompt = CAST(?1 AS TEXT) WHERE run = ?2",
            rusqlite::params![vec![0xffu8], first.as_str()],
        )
        .expect("the invalid UTF-8 prompt is stored");
    drop(connection);
    let reader = Reader::open(&path).expect("the history opens");
    let filter = LogFilter {
        team: Some(team),
        ..LogFilter::default()
    };

    let error = reader
        .runs_within(&filter, 100_000, &|| false)
        .expect_err("the round links pass the budget together");

    assert!(matches!(error, ReadError::TooLarge { limit: 100_000 }), "{error:?}");
}

#[test]
fn runs_within_cancels_while_decoding_round_links() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let (team, _run) = seeded_run_with_rounds(&path, 3_001);
    let reader = Reader::open(&path).expect("the history opens");
    let filter = LogFilter {
        team: Some(team),
        ..LogFilter::default()
    };
    let calls = Cell::new(0usize);
    let cancelled = || {
        calls.set(calls.get() + 1);
        calls.get() > 10
    };

    let error = reader
        .runs_within(&filter, 1_000_000, &cancelled)
        .expect_err("the read is cancelled while decoding the rounds");

    assert!(matches!(error, ReadError::Cancelled), "{error:?}");
}

#[test]
fn runs_within_stops_mid_work_when_cancelled_and_a_later_read_works() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let (team, first, second) = seeded_two_runs(&path, "p".repeat(512));
    let reader = Reader::open(&path).expect("the history opens");
    let filter = LogFilter {
        team: Some(team),
        ..LogFilter::default()
    };

    for cancel_after in [2usize, 3usize] {
        let calls = Cell::new(0usize);
        let cancelled = || {
            calls.set(calls.get() + 1);
            calls.get() > cancel_after
        };
        let error = reader
            .runs_within(&filter, 1_000_000, &cancelled)
            .expect_err("the read is cancelled mid-work");
        assert!(matches!(error, ReadError::Cancelled), "{error:?}");
    }

    let runs = reader
        .runs_within(&filter, 1_000_000, &|| false)
        .expect("a later read works");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs.first().expect("the first run").start.value.run, first);
    assert_eq!(runs.get(1).expect("the second run").start.value.run, second);
}
