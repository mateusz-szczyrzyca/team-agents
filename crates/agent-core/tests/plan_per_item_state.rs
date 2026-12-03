//! A state written before the plan of a task was judged per item: a run of the next item judges the plan again, and a
//! run of the same item keeps the send-backs.
use std::error::Error;

use agent_core::ids::{RoundId, RunId, TaskId};
use agent_core::state::{NewRun, PlanStage, State, Timestamp};

/// A state of today: task 2 was sent back three times and released, on the round of item 1.2; task 3 was sent back
/// once, on the round of item 2.1.
const FIXTURE: &str = include_str!("fixtures/state-before-plan-per-item.json");

/// The send-backs and the stage of the plan the task keeps in the first team of `state`.
fn keeping(state: &State, task: &TaskId) -> Result<(u32, PlanStage), Box<dyn Error>> {
    let team = state.teams().first().ok_or("the state has no team")?;
    let (_, member) = team.find(task).ok_or("the task is not in the team")?;
    let plan = member.plan().ok_or("the task keeps no plan")?;
    Ok((plan.sent_back(), plan.stage()))
}

/// A run with the ID `id` of task `task` that starts at 2026-11-11 19:30 UTC and works for `round`.
fn run_for(id: &str, task: &TaskId, round: &str) -> Result<(TaskId, NewRun), Box<dyn Error>> {
    let run = NewRun {
        id: id.parse::<RunId>()?,
        at: "2026-11-11T19:30:00Z".parse::<Timestamp>()?,
        session: None,
        rounds: vec![round.parse::<RoundId>()?],
    };
    Ok((task.clone(), run))
}

#[test]
fn a_state_of_today_judges_the_plan_again_in_the_next_item_and_keeps_it_in_the_same_one() -> Result<(), Box<dyn Error>>
{
    let mut state = State::from_json(FIXTURE)?;
    let task2: TaskId = "task-20261111-153002-k3x9".parse()?;
    let task3: TaskId = "task-20261111-153003-k3x9".parse()?;
    assert_eq!(keeping(&state, &task2)?, (3, PlanStage::Released));
    assert_eq!(keeping(&state, &task3)?, (1, PlanStage::Open));

    // The round of item 2.1 is the next item for task 2: its plan is judged again.
    let (task, run) = run_for("run-20261111-153004-r7q2", &task2, "round-20261111-153002-q1w2")?;
    state.begin_run(&task, run)?;
    assert_eq!(keeping(&state, &task2)?, (0, PlanStage::Open));

    // Task 3 runs again for item 2.1: the same item keeps its send-back.
    let (task, run) = run_for("run-20261111-153005-r7q2", &task3, "round-20261111-153002-q1w2")?;
    state.begin_run(&task, run)?;
    assert_eq!(keeping(&state, &task3)?, (1, PlanStage::Open));
    Ok(())
}
