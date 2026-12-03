//! The runs started in a time range, read through `Reader::prompts_between` and `Reader::run_usages_between`: `from`
//! is inclusive, `to` is exclusive, and the rows come oldest first whatever order they were written in.

use std::path::PathBuf;
use std::str::FromStr;

use agent_core::cli::RunUsage;
use agent_core::history::RunStart;
use agent_core::ids::RunId;
use agent_core::kinds::{CliKind, Role};
use agent_core::state::Timestamp;
use agent_runtime::history::{HistoryDb, PromptRow, Reader, RunUsageRecord, Store};

use super::support::{RunWorld, at, complete, database};

/// Writes three runs of one team, started at `starts` seconds after the fixture's base, in that order: the first is
/// a member on Claude with the prompt `first prompt`, the second a coordinator on Codex with `second prompt`, the
/// third a member on Claude with `third prompt`. Returns the directory that keeps the file, the file, the open
/// database and the runs in written order.
fn three_runs(starts: [i64; 3]) -> (tempfile::TempDir, PathBuf, HistoryDb, Vec<RunId>) {
    let (dir, path, mut db) = database();
    let mut world = complete(7);
    let template = world.runs[0].start.clone();
    world.runs = (1..=3)
        .map(|number| RunWorld {
            start: RunStart {
                run: RunId::from_str(&format!("run-20261203-120000-aaa{number}")).unwrap(),
                ..template.clone()
            },
            launch: None,
            steps: Vec::new(),
            end: None,
            changes: None,
        })
        .collect();
    let roles = [Role::Member, Role::Coordinator, Role::Member];
    let clis = [CliKind::Claude, CliKind::Codex, CliKind::Claude];
    let prompts = ["first prompt", "second prompt", "third prompt"];
    for (index, run) in world.runs.iter_mut().enumerate() {
        run.start.at = at(starts[index], 0);
        run.start.role = roles[index];
        run.start.agent.cli = clis[index];
        run.start.prompt = prompts[index].to_owned();
    }
    db.write(&world.records()).unwrap();
    let runs = world.runs.iter().map(|run| run.start.run.clone()).collect();
    (dir, path, db, runs)
}

#[test]
fn the_runs_started_in_the_range_come_oldest_first_with_their_prompts() {
    // The first run is written last-but-one in time: the rows must still follow the start times.
    let (_dir, path, _db, runs) = three_runs([200, 100, 300]);
    let reader = Reader::open(&path).unwrap();

    let rows = reader.prompts_between(at(100, 0), at(300, 0)).unwrap();

    assert_eq!(
        rows,
        vec![
            PromptRow {
                run: runs[1].clone(),
                at: at(100, 0),
                role: Role::Coordinator,
                cli: CliKind::Codex,
                prompt: "second prompt".to_owned(),
            },
            PromptRow {
                run: runs[0].clone(),
                at: at(200, 0),
                role: Role::Member,
                cli: CliKind::Claude,
                prompt: "first prompt".to_owned(),
            },
        ]
    );
    assert_eq!(reader.prompts_between(at(400, 0), at(500, 0)).unwrap(), Vec::new());
}

#[test]
fn a_run_started_exactly_at_the_end_of_the_range_is_left_out() {
    let (_dir, path, _db, runs) = three_runs([100, 200, 300]);
    let reader = Reader::open(&path).unwrap();

    let rows = reader.prompts_between(at(100, 0), at(300, 0)).unwrap();

    assert_eq!(
        rows.iter().map(|row| row.run.clone()).collect::<Vec<_>>(),
        vec![runs[0].clone(), runs[1].clone()]
    );
}

#[test]
fn run_usages_leave_out_a_run_without_a_usage_row() {
    let (_dir, path, mut db, runs) = three_runs([200, 100, 300]);
    let usage = |first_context| RunUsage {
        first_context: Some(first_context),
        last_context: Some(first_context + 1),
        tokens_written: None,
        cost_usd: Some(0.5),
    };
    db.write_usage(&[
        RunUsageRecord {
            run: runs[0].clone(),
            usage: usage(1_000),
        },
        RunUsageRecord {
            run: runs[2].clone(),
            usage: usage(3_000),
        },
    ])
    .unwrap();
    let reader = Reader::open(&path).unwrap();

    let rows = reader.run_usages_between(at(0, 0), at(1_000, 0)).unwrap();

    assert_eq!(
        rows,
        vec![
            (runs[0].clone(), at(200, 0), Role::Member, CliKind::Claude, usage(1_000)),
            (runs[2].clone(), at(300, 0), Role::Member, CliKind::Claude, usage(3_000)),
        ]
    );
}

/// The usage written for a run in the tests below: `first_context` tokens in its first call, one more in its last.
fn usage_of(first_context: u64) -> RunUsage {
    RunUsage {
        first_context: Some(first_context),
        last_context: Some(first_context + 1),
        tokens_written: None,
        cost_usd: None,
    }
}

/// Writes for each of `runs` a usage row whose first context is `1_000` times its position plus one.
fn with_usages(db: &mut HistoryDb, runs: &[RunId]) {
    let records = runs
        .iter()
        .zip(1_u64..)
        .map(|(run, number)| RunUsageRecord {
            run: run.clone(),
            usage: usage_of(number * 1_000),
        })
        .collect::<Vec<_>>();
    db.write_usage(&records).unwrap();
}

#[test]
fn run_usages_keep_a_run_started_at_from_and_leave_out_the_runs_before_from_and_at_to() {
    let (_dir, path, mut db, runs) = three_runs([100, 200, 300]);
    with_usages(&mut db, &runs);
    let reader = Reader::open(&path).unwrap();

    let rows = reader.run_usages_between(at(200, 0), at(300, 0)).unwrap();

    assert_eq!(
        rows,
        vec![(
            runs[1].clone(),
            at(200, 0),
            Role::Coordinator,
            CliKind::Codex,
            usage_of(2_000)
        )]
    );
}

#[test]
fn run_usages_come_oldest_first_whatever_order_the_runs_were_written_in() {
    let (_dir, path, mut db, runs) = three_runs([300, 100, 200]);
    with_usages(&mut db, &runs);
    let reader = Reader::open(&path).unwrap();

    let rows = reader.run_usages_between(at(0, 0), at(1_000, 0)).unwrap();

    assert_eq!(
        rows,
        vec![
            (
                runs[1].clone(),
                at(100, 0),
                Role::Coordinator,
                CliKind::Codex,
                usage_of(2_000)
            ),
            (
                runs[2].clone(),
                at(200, 0),
                Role::Member,
                CliKind::Claude,
                usage_of(3_000)
            ),
            (
                runs[0].clone(),
                at(300, 0),
                Role::Member,
                CliKind::Claude,
                usage_of(1_000)
            ),
        ]
    );
}

#[test]
fn a_range_after_every_run_an_empty_range_and_a_reversed_range_give_no_runs() {
    let (_dir, path, mut db, runs) = three_runs([100, 200, 300]);
    with_usages(&mut db, &runs);
    let reader = Reader::open(&path).unwrap();

    for (from, to) in [(400, 500), (100, 100), (300, 100)] {
        assert_eq!(
            reader.prompts_between(at(from, 0), at(to, 0)).unwrap(),
            Vec::new(),
            "prompts in [{from}, {to})"
        );
        assert_eq!(
            reader.run_usages_between(at(from, 0), at(to, 0)).unwrap(),
            Vec::new(),
            "usages in [{from}, {to})"
        );
    }
}

#[test]
fn the_runs_of_every_team_are_read() {
    let (_dir, path, mut db, runs) = three_runs([100, 200, 300]);
    let mut other = complete(8);
    other.runs.truncate(1);
    other.runs[0].start.at = at(150, 0);
    let other_run = other.runs[0].start.run.clone();
    let other_team = other.runs[0].start.team.clone();
    db.write(&other.records()).unwrap();
    let reader = Reader::open(&path).unwrap();

    let rows = reader.prompts_between(at(0, 0), at(1_000, 0)).unwrap();

    assert_ne!(other_team, complete(7).team.team);
    assert_eq!(
        rows.iter().map(|row| row.run.clone()).collect::<Vec<_>>(),
        vec![runs[0].clone(), other_run, runs[1].clone(), runs[2].clone()]
    );
}

#[test]
fn a_history_written_before_the_usage_table_reads_its_runs_and_no_usages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(include_str!("../fixtures/history-before-run-usage-v21-with-run.sql"))
        .unwrap();
    let reader = Reader::open(&path).unwrap();
    let from = Timestamp::from_str("2026-11-20T00:00:00Z").unwrap();
    let to = Timestamp::from_str("2026-11-21T00:00:00Z").unwrap();

    let prompts = reader.prompts_between(from, to).unwrap();
    let usages = reader.run_usages_between(from, to).unwrap();

    assert_eq!(
        prompts,
        vec![PromptRow {
            run: RunId::from_str("run-20261120-100100-lg01").unwrap(),
            at: Timestamp::from_str("2026-11-20T10:01:00Z").unwrap(),
            role: Role::Solo,
            cli: CliKind::Claude,
            prompt: "Do the work.".to_owned(),
        }]
    );
    assert_eq!(usages, Vec::new());
}
