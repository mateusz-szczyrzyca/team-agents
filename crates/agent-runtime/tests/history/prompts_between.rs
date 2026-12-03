//! The runs started in a time range, read through `Reader::prompts_between` and `Reader::run_usages_between`: `from`
//! is inclusive, `to` is exclusive, and the rows come oldest first whatever order they were written in.

use std::path::PathBuf;
use std::str::FromStr;

use agent_core::cli::RunUsage;
use agent_core::history::RunStart;
use agent_core::ids::RunId;
use agent_core::kinds::{CliKind, Role};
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
