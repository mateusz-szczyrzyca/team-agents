//! A history written by the version that made `plan_seeded` events (schema 61), before steps could be results: it opens,
//! is migrated to the version that adds them, keeps its rows and then takes a result.

use agent_core::cli::{ActivityEvent, CallOutcome, CallResult};
use agent_core::ids::RunId;
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Reader};
use rusqlite::Connection;

use super::support::roomy;

/// The run of the one step the fixture history holds.
const RUN: &str = "run-20261126-100000-r1r1";

/// A history in the shape of schema 61, with one command step of a run.
fn version_61() -> (tempfile::TempDir, std::path::PathBuf, RunId) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("../fixtures/history-before-step-results-v61.sql"))
        .unwrap();
    raw.execute_batch(&format!(
        "INSERT INTO runs (run, team, task, at, agent, tier, cli, role, why, prompt, worktree, branch, cut) \
         VALUES ('{RUN}', 'team-20261126-100000-t1t1', 'task-20261126-100000-k1k1', \
         '2026-04-13T08:59:00Z', 'claude-1', 'normal', 'claude', 'solo', 'first_run', 'p', '/w', 'b', '');\
         INSERT INTO steps (run, n, at, kind, text, cut) \
         VALUES ('{RUN}', 1, '2026-04-13T09:00:00Z', 'command', 'cargo test', '');"
    ))
    .unwrap();
    (dir, path, RUN.parse().unwrap())
}

#[test]
fn the_fixture_is_at_the_version_before_the_results_migration() {
    let (_dir, path, _run) = version_61();
    let raw = Connection::open(&path).unwrap();
    let user_version =
        |raw: &Connection| -> u32 { raw.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap() };
    let results = MIGRATIONS
        .iter()
        .find(|migration| migration.sql == include_str!("../../src/history/062-step-results.sql"))
        .unwrap()
        .version;

    assert_eq!(user_version(&raw), 61);
    drop(raw);
    drop(HistoryDb::open(&path, roomy()).unwrap());

    let migrated = Connection::open(&path).unwrap();
    assert_eq!(results, 62);
    assert!(user_version(&migrated) >= results);
}

#[test]
fn a_history_of_schema_61_is_migrated_keeps_its_steps_and_takes_a_result() {
    let (_dir, path, run) = version_61();
    let told = Reader::open(&path).unwrap().steps(&run).unwrap();

    drop(HistoryDb::open(&path, roomy()).unwrap());

    let after = Reader::open(&path).unwrap().steps(&run).unwrap();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].value.event, ActivityEvent::Command("cargo test".to_owned()));
    assert_eq!(after, told);
    let raw = Connection::open(&path).unwrap();
    let inserted = raw.execute(
        &format!(
            "INSERT INTO steps (run, n, at, kind, text, cut, call, outcome, exit_code, duration_ms) \
             VALUES ('{RUN}', 2, '2026-04-13T09:00:01Z', 'result', 'command: cargo test', '', 1, 'failed', 101, 20)"
        ),
        [],
    );
    assert!(matches!(inserted, Ok(1)), "{inserted:?}");
    let read = Reader::open(&path).unwrap().steps(&run).unwrap();
    assert_eq!(
        read[1].value.event,
        ActivityEvent::Ended {
            call: 1.try_into().unwrap(),
            label: "command: cargo test".to_owned(),
            result: CallResult {
                outcome: CallOutcome::Failed,
                exit_code: Some(101),
                duration: Some(std::time::Duration::from_millis(20)),
                failure: None,
            },
        }
    );
}
