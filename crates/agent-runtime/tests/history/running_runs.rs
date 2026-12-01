//! The reads behind the current model actions block: the runs of a team that have no end, and the newest tool call
//! of a run with the step after it. The expected values come from the whole history, read by the older queries.
//! Generated values come from a seeded source: a failure names its seed.

use agent_core::cli::ActivityEvent;
use std::str::FromStr;

use agent_core::ids::TeamId;
use agent_runtime::history::{LastToolCall, Reader, Store};

use super::support::{World, database, world};

/// Whether a step is a tool call: the kinds the current actions block shows as the last action.
fn is_tool_call(event: &ActivityEvent) -> bool {
    matches!(
        event,
        ActivityEvent::Command(_)
            | ActivityEvent::FileEdit { .. }
            | ActivityEvent::BusCall { .. }
            | ActivityEvent::ToolCall { .. }
    )
}

/// A world that has a run without an end, so that the running runs are not empty.
fn world_with_a_running_run() -> World {
    (1..200)
        .map(world)
        .find(|world| world.runs.iter().any(|run| run.end.is_none()))
        .expect("a seed with a running run")
}

#[test]
fn the_running_runs_of_a_team_are_the_runs_without_an_end_oldest_first() {
    let (_dir, path, mut db) = database();
    let written = world_with_a_running_run();
    db.write(&written.records()).unwrap();
    let team = written
        .runs
        .iter()
        .find(|run| run.end.is_none())
        .expect("a running run")
        .start
        .team
        .clone();
    let reader = Reader::open(&path).unwrap();
    let expected: Vec<_> = reader
        .runs_of_team(&team)
        .unwrap()
        .into_iter()
        .filter(|run| run.end.is_none())
        .collect();

    let running = reader.running_runs_of_team(&team).unwrap();

    assert_ne!(expected, Vec::new());
    assert_eq!(running, expected);
}

#[test]
fn the_running_runs_leave_out_the_runs_of_other_teams() {
    let (_dir, path, mut db) = database();
    let written = world_with_a_running_run();
    db.write(&written.records()).unwrap();
    let team = written
        .runs
        .iter()
        .find(|run| run.end.is_none())
        .expect("a running run")
        .start
        .team
        .clone();
    let other = TeamId::from_str("team-20261111-193000-a1b2").unwrap();
    let reader = Reader::open(&path).unwrap();

    let own = reader.running_runs_of_team(&team).unwrap();
    let elsewhere = reader.running_runs_of_team(&other).unwrap();

    assert_ne!(own, Vec::new());
    assert_eq!(elsewhere, Vec::new());
}

#[test]
fn the_last_tool_call_is_the_newest_one_with_the_step_after_it() {
    let (_dir, path, mut db) = database();
    let written = (1..200)
        .map(world)
        .find(|world| {
            world
                .runs
                .iter()
                .any(|run| run.steps.iter().any(|step| is_tool_call(&step.event)))
        })
        .expect("a seed with a tool call");
    db.write(&written.records()).unwrap();
    let reader = Reader::open(&path).unwrap();

    for run in &written.runs {
        let steps = reader.steps(&run.start.run).unwrap();
        let newest = steps.iter().rposition(|step| is_tool_call(&step.value.event));
        let expected = newest.map(|index| LastToolCall {
            call: steps[index].clone(),
            next: steps.get(index + 1).cloned(),
        });

        assert_eq!(reader.last_tool_call(&run.start.run).unwrap(), expected);
    }
}
