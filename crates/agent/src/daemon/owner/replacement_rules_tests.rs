//! The rules file of a repository drives the take-over of a task that waits for its busy agent: `[replacement]
//! busy_after` of `rules/team-agents.toml` is read for a team on that repository, not the value of `agents.toml`.

use agent_core::ids::TaskId;

use super::fixture::Daemon;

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
    member.transition(agent_core::status::TaskStatus::Running).unwrap();
    member.transition(agent_core::status::TaskStatus::Done).unwrap();
}

// Rule: with `[replacement] busy_after = 1` in the repository's rules file the task is handed over after two
// seconds, although agents.toml still holds the 900 seconds the wait comes from today.
#[tokio::test]
async fn the_busy_wait_of_the_rules_file_hands_the_task_over() {
    let (mut state, task) = waiting_after_one_takeover();
    free_candidate_outside(&mut state);
    let daemon = Daemon::new(&state, None);
    daemon.configure("\n[replacement]\nagents = [\"claude-2\"]\nbusy_after = 900\nreplacements = 1\n");
    daemon.rules("[replacement]\nbusy_after = 1\n");
    daemon.clock.advance(time::Duration::seconds(2));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let changed = owner
        .hand_over_busy_wait(&task)
        .await
        .expect("the hand-over is decided");

    assert!(
        changed,
        "busy_after of the rules file, not agents.toml, hands the task over"
    );
    assert_eq!(
        owner.parts.state.find_task(&task).unwrap().member.agent().name(),
        "claude-2"
    );
}

// Rule: with no `[replacement]` key in the repository's rules file the task keeps waiting for the busy agent the
// global configuration says it waits for; a repository without rules behaves exactly as before.
#[tokio::test]
async fn without_rules_the_global_busy_wait_keeps_the_task_waiting() {
    let (mut state, task) = waiting_after_one_takeover();
    free_candidate_outside(&mut state);
    let daemon = Daemon::new(&state, None);
    daemon.configure("\n[replacement]\nagents = [\"claude-2\"]\nbusy_after = 900\nreplacements = 1\n");
    daemon.clock.advance(time::Duration::seconds(2));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let changed = owner
        .hand_over_busy_wait(&task)
        .await
        .expect("the hand-over is decided");

    assert!(!changed, "the 900 seconds of agents.toml are not over yet: {changed}");
    assert_eq!(
        owner.parts.state.find_task(&task).unwrap().member.agent().name(),
        "claude-3"
    );
}
