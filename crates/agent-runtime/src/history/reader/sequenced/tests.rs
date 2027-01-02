//! Bounded record reads: auxiliary loads and links stay inside the budget and stop when cancelled.

use std::cell::Cell;
use std::num::NonZeroU32;

use agent_core::history::{
    AgentIdentity, EventRecord, HistoryEvent, HowChosen, MaxTextBytes, PlanEntry, Record, RunStart, RunWhy, Step,
    TeamStart,
};
use agent_core::ids::{AgentName, RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::state::MergeMode;
use agent_core::story::Selection;

use super::*;
use crate::history::{HistoryDb, Reader, Store};

fn team() -> TeamId {
    "team-20261121-132909-4qem".parse().expect("a literal id is valid")
}

fn at() -> agent_core::state::Timestamp {
    "2026-11-21T12:50:00Z".parse().expect("a literal time is valid")
}

fn team_start(plan: Vec<PlanEntry>) -> Record {
    Record::Team(Box::new(TeamStart {
        team: team(),
        at: at(),
        repo: "example".to_owned(),
        base_branch: "main".parse().expect("a literal branch is valid"),
        merge: MergeMode::NoMerge,
        task_list: "1.1 Do the thing\n".to_owned(),
        plan,
    }))
}

fn plan_entry(position: u32) -> PlanEntry {
    PlanEntry {
        agent: "agent-one".parse::<AgentName>().expect("a literal name is valid"),
        position: NonZeroU32::new(position).expect("positions count from one"),
        role: Role::Member,
        how: HowChosen::Named,
    }
}

fn run_start(run: RunId, rounds: Vec<RoundId>) -> Record {
    Record::Run(Box::new(RunStart {
        run,
        team: team(),
        task: "task-20261121-132909-0001"
            .parse::<TaskId>()
            .expect("a literal id is valid"),
        at: at(),
        agent: AgentIdentity {
            name: "agent-one".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Member,
        rounds,
        why: RunWhy::FirstRun,
        prompt: String::new(),
        worktree: "/home/example/worktrees/example/task"
            .parse()
            .expect("a literal path is valid"),
        branch: "agents/example/task".parse().expect("a literal branch is valid"),
        session: None,
    }))
}

fn run_start_with_prompt(run: RunId, prompt: String) -> Record {
    Record::Run(Box::new(RunStart {
        run,
        team: team(),
        task: "task-20261121-132909-0001"
            .parse::<TaskId>()
            .expect("a literal id is valid"),
        at: at(),
        agent: AgentIdentity {
            name: "agent-one".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Member,
        rounds: Vec::new(),
        why: RunWhy::FirstRun,
        prompt,
        worktree: "/home/example/worktrees/example/task"
            .parse()
            .expect("a literal path is valid"),
        branch: "agents/example/task".parse().expect("a literal branch is valid"),
        session: None,
    }))
}

#[test]
fn an_over_budget_step_is_refused_before_its_text_is_decoded() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let run: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let records = vec![
        team_start(Vec::new()),
        run_start(run.clone(), Vec::new()),
        Record::Step(Box::new(Step {
            run: run.clone(),
            number: NonZeroU32::new(1).expect("a step number starts at one"),
            at: at(),
            event: agent_core::cli::ActivityEvent::Command("x".repeat(5_000)),
        })),
    ];
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "UPDATE steps SET text = CAST(zeroblob(4999) || X'80' AS TEXT) WHERE run = ?1 AND n = 1",
        rusqlite::params![run.as_str()],
    )
    .expect("the step text is not decodable as a string");
    let reader = Reader::open(&path).expect("the history opens");

    let error = reader
        .records_within(&Selection::Team(team()), 2_000, &|| false)
        .expect_err("the step text passes the budget");

    assert!(matches!(error, ReadError::TooLarge { limit: 2_000 }), "{error:?}");
}

#[test]
fn an_over_budget_prompt_is_refused_before_its_text_is_decoded() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let run: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let records = vec![
        team_start(Vec::new()),
        run_start_with_prompt(run.clone(), "p".repeat(5_000)),
    ];
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "UPDATE runs SET prompt = CAST(zeroblob(4999) || X'80' AS TEXT) WHERE run = ?1",
        rusqlite::params![run.as_str()],
    )
    .expect("the prompt is not decodable as a string");
    let reader = Reader::open(&path).expect("the history opens");

    let error = reader
        .records_within(&Selection::Team(team()), 2_000, &|| false)
        .expect_err("the prompt passes the budget");

    assert!(matches!(error, ReadError::TooLarge { limit: 2_000 }), "{error:?}");
}

#[test]
fn an_over_budget_event_payload_is_refused_before_the_row_is_retrieved() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let records = vec![
        team_start(Vec::new()),
        Record::Event(Box::new(EventRecord {
            at: at(),
            team: team(),
            rounds: Vec::new(),
            event: HistoryEvent::QuestionAsked {
                task: "task-20261121-132909-0001"
                    .parse::<TaskId>()
                    .expect("a literal id is valid"),
                number: NonZeroU32::new(1).expect("a question number starts at one"),
                text: "q".repeat(5_000),
            },
        })),
    ];
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "UPDATE history_records SET cut = CAST(zeroblob(4999) || X'80' AS TEXT) WHERE kind = 'question_asked'",
        [],
    )
    .expect("the cut is not decodable as a string");
    let reader = Reader::open(&path).expect("the history opens");

    let error = reader
        .records_within(&Selection::Team(team()), 2_000, &|| false)
        .expect_err("the payload passes the budget");

    assert!(matches!(error, ReadError::TooLarge { limit: 2_000 }), "{error:?}");
}

#[test]
fn every_duplicate_round_link_is_counted_in_the_raw_budget() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let rounds: Vec<RoundId> = (1..=20)
        .map(|n| {
            format!("round-20261121-132909-{n:04x}")
                .parse()
                .expect("a literal id is valid")
        })
        .collect();
    let records = vec![
        team_start(Vec::new()),
        Record::Event(Box::new(EventRecord {
            at: at(),
            team: team(),
            rounds,
            event: HistoryEvent::TeamEnded {},
        })),
    ];
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    let reader = Reader::open(&path).expect("the history opens");
    let calls = Cell::new(0usize);
    let cancelled = || {
        calls.set(calls.get() + 1);
        calls.get() > 21
    };

    let error = reader
        .records_within(&Selection::Team(team()), 400, &cancelled)
        .expect_err("the links pass the raw budget");

    assert!(matches!(error, ReadError::TooLarge { limit: 400 }), "{error:?}");
}

#[test]
fn a_bounded_read_decodes_only_the_step_it_needs() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let run: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let records = vec![
        team_start(Vec::new()),
        run_start(run.clone(), Vec::new()),
        Record::Step(Box::new(Step {
            run: run.clone(),
            number: NonZeroU32::new(1).expect("a step number starts at one"),
            at: at(),
            event: agent_core::cli::ActivityEvent::Command("first".to_owned()),
        })),
    ];
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "INSERT INTO steps (run, n, at, kind, text, cut) VALUES (?1, 2, 'not-a-time', 'message', 'second', '')",
        rusqlite::params![run.as_str()],
    )
    .expect("the corrupt step is inserted");
    let reader = Reader::open(&path).expect("the history opens");

    let records = reader
        .records_within(&Selection::Team(team()), 1_000_000, &|| false)
        .expect("the selected step is read without the corrupt other step");

    assert_eq!(records.len(), 3);
}

#[test]
fn a_cancelled_plan_load_stops_before_the_rest() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let plan = (1..=4).map(plan_entry).collect();
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    db.write(&[team_start(plan)]).expect("the records are written");
    let reader = Reader::open(&path).expect("the history opens");
    let calls = Cell::new(0usize);
    let cancelled = || {
        calls.set(calls.get() + 1);
        calls.get() > 4
    };

    let error = reader
        .records_within(&Selection::Team(team()), 1_000_000, &cancelled)
        .expect_err("the plan load is cancelled");

    assert!(matches!(error, ReadError::Cancelled), "{error:?}");
}

#[test]
fn a_plan_over_the_budget_is_refused_before_the_rest_is_read() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let plan = (1..=4).map(plan_entry).collect();
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    db.write(&[team_start(plan)]).expect("the records are written");
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "INSERT INTO plan (team, position, agent, role, how, drawn_among) VALUES (?1, 5, 'bad name', 'member', 'named', NULL)",
        rusqlite::params![team().as_str()],
    )
    .expect("the invalid plan row is inserted");
    let reader = Reader::open(&path).expect("the history opens");

    let error = reader
        .records_within(&Selection::Team(team()), 200, &|| false)
        .expect_err("the plan passes the budget");

    assert!(matches!(error, ReadError::TooLarge { limit: 200 }), "{error:?}");
}

#[test]
fn an_unknown_round_still_reads_as_none() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let reader = Reader::open(&path).expect("the history opens");
    let round: RoundId = "round-20261121-132909-zzzz".parse().expect("a literal id is valid");

    let records = reader
        .records_within(&Selection::Round(round), 1_000, &|| false)
        .expect("an unknown round is empty");

    assert_eq!(records, Vec::<SequencedRecord>::new());
}

#[test]
fn an_unknown_team_still_reads_as_empty() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let reader = Reader::open(&path).expect("the history opens");

    let records = reader
        .records_within(&Selection::Team(team()), 1_000, &|| false)
        .expect("an unknown team is empty");

    assert_eq!(records, Vec::<SequencedRecord>::new());
}

#[test]
fn the_byte_length_queries_use_octet_length_without_casting_columns() {
    let reader_source = include_str!("../../reader.rs");
    let sequenced_source = include_str!("../sequenced.rs");

    assert!(
        !reader_source.contains("length(CAST(") && !sequenced_source.contains("length(CAST("),
        "a byte-length query casts its column to BLOB, which makes SQLite materialise the whole value"
    );
    assert!(
        reader_source.contains("octet_length("),
        "the byte-length queries count octets"
    );
}
