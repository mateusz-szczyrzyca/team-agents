//! A state written before the plan of a task was judged per item: a run of the next item judges the plan again, and a
//! run of the same item keeps the send-backs.
use agent_core::ids::{RoundId, RunId, TaskId};
use agent_core::state::{NewRun, PlanStage, State, Timestamp};

/// A state of today: task 2 was sent back three times and released, on the round of item 1.2; task 3 was sent back
/// once, on the round of item 2.1.
const FIXTURE: &str = include_str!("fixtures/state-before-plan-per-item.json");

/// The send-backs and the stage of the plan the task keeps.
fn keeping(state: &State, task: &TaskId) -> (u32, PlanStage) {
    let (_, member) = state.teams()[0].find(task).expect("the task is in the team");
    let plan = member.plan().expect("the task keeps a plan");
    (plan.sent_back(), plan.stage())
}

/// A run of `task` that starts at 2026-11-11 19:30 UTC and works for `round`.
fn run_for(id: &str, task: &TaskId, round: &str) -> (TaskId, NewRun) {
    let run = NewRun {
        id: id.parse::<RunId>().expect("a run ID"),
        at: "2026-11-11T19:30:00Z".parse::<Timestamp>().expect("a timestamp"),
        session: None,
        rounds: vec![round.parse::<RoundId>().expect("a round ID")],
    };
    (task.clone(), run)
}

#[test]
fn a_state_of_today_judges_the_plan_again_in_the_next_item_and_keeps_it_in_the_same_one() {
    let mut state = State::from_json(FIXTURE).expect("the state of today loads");
    let task2: TaskId = "task-20261111-153002-k3x9".parse().expect("a task ID");
    let task3: TaskId = "task-20261111-153003-k3x9".parse().expect("a task ID");
    assert_eq!(keeping(&state, &task2), (3, PlanStage::Released));
    assert_eq!(keeping(&state, &task3), (1, PlanStage::Open));

    // The round of item 2.1 is the next item for task 2: its plan is judged again.
    let (task, run) = run_for("run-20261111-153004-r7q2", &task2, "round-20261111-153002-q1w2");
    state.begin_run(&task, run).expect("the run starts");
    assert_eq!(keeping(&state, &task2), (0, PlanStage::Open));

    // Task 3 runs again for item 2.1: the same item keeps its send-back.
    let (task, run) = run_for("run-20261111-153005-r7q2", &task3, "round-20261111-153002-q1w2");
    state.begin_run(&task, run).expect("the run starts");
    assert_eq!(keeping(&state, &task3), (1, PlanStage::Open));
}
