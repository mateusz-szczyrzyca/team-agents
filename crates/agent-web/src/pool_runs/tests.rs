use super::*;

use std::error::Error;

use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunEndRecord, RunStart, RunWhy};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::state::RunEnd;
use agent_runtime::history::{HistoryDb, Store};

/// Team selected by the tests.
const TEAM: &str = "team-20261111-193000-a1b2";
/// First worker task.
const FIRST: &str = "task-20261111-193000-0001";
/// Second worker task.
const SECOND: &str = "task-20261111-193000-0002";

/// A stored run independent of state membership.
fn start(number: u32, task: &str, team: &str, role: Role, at: &str) -> Result<Record, Box<dyn Error>> {
    Ok(Record::Run(Box::new(RunStart {
        run: format!("run-20261111-193000-{number:04}").parse()?,
        task: task.parse()?,
        team: team.parse()?,
        at: at.parse()?,
        agent: AgentIdentity {
            name: "pool-qwen".to_owned(),
            tier: Tier::Worker,
            cli: CliKind::Codex,
            model: None,
        },
        role,
        rounds: Vec::new(),
        why: RunWhy::FirstRun,
        prompt: String::new(),
        worktree: "/work/example".parse()?,
        branch: "agents/pool/task".parse()?,
        session: None,
    })))
}

/// A reported run end.
fn end(number: u32, at: &str, outcome: RunOutcome) -> Result<Record, Box<dyn Error>> {
    Ok(Record::RunEnd(Box::new(RunEndRecord {
        run: format!("run-20261111-193000-{number:04}").parse()?,
        at: at.parse()?,
        end: RunEnd::Reported { outcome },
        final_message: None,
    })))
}

/// Seeds a real, temporary history database.
fn history(records: &[Record]) -> Result<(tempfile::TempDir, Reader), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("history.db");
    let mut db = HistoryDb::open(&path, MaxTextBytes::default())?;
    db.write(records)?;
    Ok((dir, Reader::open(&path)?))
}

#[test]
fn of_team_keeps_only_its_worker_tasks_newest_first() -> Result<(), Box<dyn Error>> {
    let (_dir, reader) = history(&[
        start(1, FIRST, TEAM, Role::Worker, "2026-11-11T19:00:00Z")?,
        start(2, SECOND, TEAM, Role::Worker, "2026-11-11T20:00:00Z")?,
        start(
            3,
            "task-20261111-193000-0003",
            TEAM,
            Role::Member,
            "2026-11-11T21:00:00Z",
        )?,
        start(
            4,
            "task-20261111-193000-0004",
            "team-20261111-193000-bbbb",
            Role::Worker,
            "2026-11-11T22:00:00Z",
        )?,
    ])?;
    let tasks = of_team(&reader, &TEAM.parse()?)?;
    assert_eq!(
        tasks.iter().map(|task| task.task.as_str()).collect::<Vec<_>>(),
        [SECOND, FIRST]
    );
    assert_eq!(tasks[0].agent, "pool-qwen".parse()?);
    assert_eq!(tasks[0].team, TEAM.parse()?);
    Ok(())
}

#[test]
fn two_runs_keep_first_start_and_newest_end_and_outcome() -> Result<(), Box<dyn Error>> {
    let (_dir, reader) = history(&[
        start(1, FIRST, TEAM, Role::Worker, "2026-11-11T19:00:00Z")?,
        end(1, "2026-11-11T19:10:00Z", RunOutcome::Failed)?,
        start(2, FIRST, TEAM, Role::Worker, "2026-11-11T20:00:00Z")?,
        end(2, "2026-11-11T20:10:00Z", RunOutcome::Done)?,
    ])?;
    let expected = WorkerTask {
        task: FIRST.parse()?,
        agent: "pool-qwen".parse()?,
        team: TEAM.parse()?,
        started: "2026-11-11T19:00:00Z".parse()?,
        ended: Some("2026-11-11T20:10:00Z".parse()?),
        outcome: Some(RunOutcome::Done),
    };
    assert_eq!(of_team(&reader, &TEAM.parse()?)?, vec![expected.clone()]);
    assert_eq!(of_task(&reader, &FIRST.parse()?)?, Some(expected));
    Ok(())
}

#[test]
fn a_resumed_task_is_running_and_member_and_unknown_tasks_are_absent() -> Result<(), Box<dyn Error>> {
    let (_dir, reader) = history(&[
        start(1, FIRST, TEAM, Role::Worker, "2026-11-11T19:00:00Z")?,
        end(1, "2026-11-11T19:10:00Z", RunOutcome::Done)?,
        start(2, FIRST, TEAM, Role::Worker, "2026-11-11T20:00:00Z")?,
        start(3, SECOND, TEAM, Role::Member, "2026-11-11T21:00:00Z")?,
    ])?;
    assert_eq!(
        of_task(&reader, &FIRST.parse()?)?.map(|task| (task.ended, task.outcome)),
        Some((None, None))
    );
    assert_eq!(of_task(&reader, &SECOND.parse()?)?, None);
    assert_eq!(of_task(&reader, &"task-20261111-193000-9999".parse()?)?, None);
    Ok(())
}

#[test]
fn recent_workers_include_running_and_the_two_hour_boundary_only() -> Result<(), Box<dyn Error>> {
    let mut task = WorkerTask {
        task: FIRST.parse()?,
        agent: "pool-qwen".parse()?,
        team: TEAM.parse()?,
        started: "2026-11-11T12:00:00Z".parse()?,
        ended: None,
        outcome: None,
    };
    let now = Some("2026-11-11T20:00:00Z".parse()?);
    assert!(task.recent(now));
    assert!(task.recent(None));
    task.ended = Some("2026-11-11T18:00:00Z".parse()?);
    assert!(task.recent(now));
    task.ended = Some("2026-11-11T17:00:00Z".parse()?);
    assert!(!task.recent(now));
    assert!(!task.recent(None));
    Ok(())
}

#[test]
fn worker_status_distinguishes_running_done_and_all_unsuccessful_outcomes() -> Result<(), Box<dyn Error>> {
    let mut task = WorkerTask {
        task: FIRST.parse()?,
        agent: "pool-qwen".parse()?,
        team: TEAM.parse()?,
        started: "2026-11-11T12:00:00Z".parse()?,
        ended: None,
        outcome: None,
    };
    assert_eq!(task.status(), "running");
    task.ended = Some(task.started);
    for (outcome, expected) in [
        (Some(RunOutcome::Done), "done"),
        (Some(RunOutcome::Failed), "failed"),
        (Some(RunOutcome::Questions), "failed"),
        (Some(RunOutcome::Sleeping), "failed"),
        (Some(RunOutcome::Excluded), "failed"),
        (None, "failed"),
    ] {
        task.outcome = outcome;
        assert_eq!(task.status(), expected);
    }
    Ok(())
}

#[test]
fn abnormal_run_ends_are_failed_worker_outcomes() -> Result<(), Box<dyn Error>> {
    for reason in [
        RunEnd::NoStatus { exit_code: Some(1) },
        RunEnd::NoStatus { exit_code: None },
        RunEnd::QuotaExhausted { resets_at: None },
        RunEnd::RateLimited,
        RunEnd::Hung,
        RunEnd::TurnLimit,
        RunEnd::Stopped,
    ] {
        let (_dir, reader) = history(&[
            start(1, FIRST, TEAM, Role::Worker, "2026-11-11T19:00:00Z")?,
            Record::RunEnd(Box::new(RunEndRecord {
                run: "run-20261111-193000-0001".parse()?,
                at: "2026-11-11T19:10:00Z".parse()?,
                end: reason,
                final_message: None,
            })),
        ])?;
        assert_eq!(
            of_task(&reader, &FIRST.parse()?)?.map(|task| task.outcome),
            Some(Some(RunOutcome::Failed))
        );
    }
    Ok(())
}

#[test]
fn invalid_stored_agent_name_reports_the_value_location() -> Result<(), Box<dyn Error>> {
    let mut record = start(1, FIRST, TEAM, Role::Worker, "2026-11-11T19:00:00Z")?;
    let Record::Run(run) = &mut record else {
        return Err("expected run".into());
    };
    run.agent.name = "invalid agent name".into();
    let (_dir, reader) = history(&[record])?;
    let error = of_team(&reader, &TEAM.parse()?).expect_err("invalid agent must fail");
    assert!(
        matches!(error, ReadError::Value { table: "runs", column: "agent", key, source: agent_runtime::history::ValueProblem::Name(_) } if key == "run-20261111-193000-0001")
    );
    Ok(())
}
