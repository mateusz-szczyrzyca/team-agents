//! Bounded reads of the runs of a scope.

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
