//! A task that the harness took over once before is still handed to a free agent of its tier when its new holder is
//! busy in another team: `[replacement] replacements` caps the takeovers of bad runs, not busy hand-overs, so one team
//! does not block another (#511).

use agent_core::ids::TaskId;
use agent_core::status::TaskStatus;

use crate::daemon::owner::fixture::Daemon;

/// A waiting ordinary member taken over once by the harness, from claude-1 to claude-3, and waiting again.
fn waiting_after_one_takeover() -> (agent_core::state::State, TaskId) {
    let mut state = crate::fixtures::team_state();
    let task = crate::fixtures::task(2);
    state
        .hand_over_task(&task, crate::fixtures::normal("claude-3"), crate::fixtures::at(0))
        .expect("the member can be handed over");
    state
        .start_waiting(&task, crate::fixtures::at(0))
        .expect("the task is there");
    (state, task)
}

/// Puts `claude-2` in a solo team of its own with a finished task: free, outside the waiting member's team.
fn free_candidate_outside(state: &mut agent_core::state::State) {
    use agent_core::state::{Crew, Member, MergeMode, TaskListText, Team};

    let task = crate::fixtures::task(5);
    let team = crate::fixtures::team_id(1);
    state
        .insert_team(Team::new(
            team.clone(),
            crate::fixtures::repo(),
            crate::fixtures::at(0),
            MergeMode::NoMerge,
            TaskListText::new("Solo task.\n".to_owned()).unwrap(),
            Crew::solo(Member::new(task.clone(), crate::fixtures::normal("claude-2"))).unwrap(),
        ))
        .unwrap();
    let mut solo = state.team_mut(&team).unwrap();
    let (_, mut member) = solo.find_mut(&task).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member.transition(TaskStatus::Done).unwrap();
}

#[tokio::test]
async fn a_task_taken_over_once_is_still_handed_over_for_a_busy_wait() {
    let (mut state, task) = waiting_after_one_takeover();
    free_candidate_outside(&mut state);
    let daemon = Daemon::new(&state, None);
    daemon.configure("\n[replacement]\nagents = [\"claude-2\"]\nbusy_after = 1\nreplacements = 1\n");
    daemon.clock.advance(time::Duration::seconds(2));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let changed = owner
        .hand_over_busy_wait(&task)
        .await
        .expect("the hand-over is decided");

    assert!(
        changed,
        "an earlier takeover does not keep the task waiting for its busy agent"
    );
    let member = owner.parts.state.find_task(&task).unwrap().member;
    assert_eq!(member.agent().name(), "claude-2");
    assert_eq!(member.past_holders().len(), 2, "claude-1 and claude-3 held it before");
}

#[tokio::test]
async fn replacements_zero_still_allows_a_busy_hand_over() {
    let mut state = crate::fixtures::team_state();
    let task = crate::fixtures::task(2);
    state
        .start_waiting(&task, crate::fixtures::at(0))
        .expect("the task is there");
    free_candidate_outside(&mut state);
    let daemon = Daemon::new(&state, None);
    daemon.configure("\n[replacement]\nagents = [\"claude-2\"]\nbusy_after = 1\nreplacements = 0\n");
    daemon.clock.advance(time::Duration::seconds(2));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let changed = owner
        .hand_over_busy_wait(&task)
        .await
        .expect("the hand-over is decided");

    assert!(
        changed,
        "replacements caps the takeovers of bad runs, not the busy hand-over"
    );
    assert_eq!(
        owner.parts.state.find_task(&task).unwrap().member.agent().name(),
        "claude-2"
    );
}
