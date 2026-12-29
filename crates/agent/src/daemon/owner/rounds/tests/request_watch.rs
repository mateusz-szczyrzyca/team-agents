//! Shared worker observations preserve the standing-item and stuck-member watches.

use std::sync::Arc;

use super::*;
use crate::daemon::owner::fixture::{Daemon, Sinks};
use crate::daemon::owner::teams::Look;
use crate::fixtures::{LIST, at, member, normal, repo, run, task, team_id};
use agent_core::state::{Crew, MergeMode, State, TaskListText, Team, TeamMembers};

/// Three sleeping tasks, with a separate unfinished item for each member.
fn sleeping_state(lead_end: RunOutcome, sibling_end: RunOutcome) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![member(2, normal("claude-2")), member(3, normal("claude-3"))],
        workers: Vec::new(),
    })
    .unwrap();
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        for (number, outcome) in [(1, lead_end), (2, sibling_end), (3, RunOutcome::Sleeping)] {
            let (_, mut member) = team.find_mut(&task(number)).unwrap();
            member.begin_run(run(number), at(1), None).unwrap();
            member.transition(TaskStatus::Running).unwrap();
            member.end_run(at(2), RunEnd::Reported { outcome }).unwrap();
            member
                .transition(if outcome == RunOutcome::Failed {
                    TaskStatus::Failed
                } else {
                    TaskStatus::Waiting
                })
                .unwrap();
        }
        for (item, assignee) in [("1.1", "claude-2"), ("1.2", "claude-3")] {
            team.open_round(
                format!("round-20261111-15300{}-k3x9", if item == "1.1" { 1 } else { 2 })
                    .parse()
                    .unwrap(),
                Some(item.parse().unwrap()),
                at(1),
            )
            .unwrap();
            team.advance_item(
                item.parse().unwrap(),
                ItemPhase::InProgress {
                    assignee: assignee.parse().unwrap(),
                    branch: format!("agents/{assignee}/item").parse().unwrap(),
                },
            )
            .unwrap();
        }
    }
    state
}

/// A stopped owner whose clock and request observation the test advances explicitly.
async fn owner_of(state: &State) -> (Daemon, Owner, Sinks, Pulls) {
    let daemon = Daemon::new(state, None);
    daemon.append_config("\n[agents.claude-3]\ncli = \"claude\"\n");
    let config = std::fs::read_to_string(daemon.config_file()).unwrap();
    std::fs::write(
        daemon.config_file(),
        config.replace(
            "normal = [\"claude-1\", \"claude-2\"]",
            "normal = [\"claude-1\", \"claude-2\", \"claude-3\"]",
        ),
    )
    .unwrap();
    let secrets = daemon.home.root().join("secrets.toml");
    std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
    std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let (owner, sinks) = daemon.bare_owner().await;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    let pulls = Pulls::new(
        Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        &owner.parts.settings,
    )
    .unwrap()
    .unwrap();
    (daemon, owner.with_pulls(pulls.clone()), sinks, pulls)
}

/// Member three has a running worker; member two must still be watched independently.
fn worker_running(owner: &mut Owner) {
    owner.watch.requests.active.insert(team_id(0));
    owner.watch.requests.observation = Observation::Available(Asking {
        delegating: HashSet::from([task(3)]),
        ..Asking::default()
    });
}

#[tokio::test]
async fn a_stuck_watch_before_the_first_team_pass_reads_the_bus() {
    let state = sleeping_state(RunOutcome::Sleeping, RunOutcome::Sleeping);
    let (daemon, mut owner, _sinks, pulls) = owner_of(&state).await;
    owner.parts.bus = agent_runtime::agentbus::AgentBus::new(
        "/bin/false".parse().unwrap(),
        daemon.home.root().to_str().unwrap().parse().unwrap(),
    );

    owner.watch_stuck_members(&pulls, &team_id(0)).await.unwrap();

    assert!(matches!(owner.watch.requests.observation, Observation::Failed(_)));
}

#[tokio::test]
async fn a_worker_does_not_hide_a_failed_siblings_standing_item() {
    let state = sleeping_state(RunOutcome::Done, RunOutcome::Failed);
    let (_daemon, mut owner, _sinks, pulls) = owner_of(&state).await;
    worker_running(&mut owner);
    owner.parts.state.escalations_mut().count_asleep_wake(team_id(0));

    owner
        .wake_sleeping_team(&pulls, &team_id(0), &mut Look::default())
        .await
        .unwrap();

    assert_eq!(owner.parts.state.escalations().asleep_wakes(&team_id(0)), 0);
    assert!(owner.watch.announced.contains(&Announcement::ItemBlocked {
        team: team_id(0),
        item: "1.1".to_owned()
    }));
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        team.find_mut(&task(2))
            .unwrap()
            .1
            .transition(TaskStatus::Queued)
            .unwrap();
    }
    owner
        .wake_sleeping_team(&pulls, &team_id(0), &mut Look::default())
        .await
        .unwrap();
    assert!(!owner.watch.announced.contains(&Announcement::ItemBlocked {
        team: team_id(0),
        item: "1.1".to_owned()
    }));
}

#[tokio::test]
async fn a_sleeping_member_is_stuck_while_its_siblings_worker_runs() {
    let state = sleeping_state(RunOutcome::Sleeping, RunOutcome::Sleeping);
    let (daemon, mut owner, _sinks, pulls) = owner_of(&state).await;
    daemon.clock.advance(time::Duration::days(1));
    worker_running(&mut owner);
    let found = owner.look_at_sleep(&team_id(0)).unwrap();
    let lead = owner.lead_of(&team_id(0)).unwrap();
    let now = Timestamp::now(&owner.parts.clock).unwrap();
    let context = Context {
        pulls: &pulls,
        team_id: &team_id(0),
        lead: &lead,
        found: &found,
        now,
    };
    let candidate = owner
        .stuck_candidates(&team_id(0))
        .into_iter()
        .find(|candidate| candidate.task == task(2))
        .unwrap();
    let Observation::Available(asking) = &owner.watch.requests.observation else {
        panic!("a successful observation")
    };

    assert_eq!(owner.step_of(&candidate, &context, asking), StuckStep::WakeMember);
    assert_eq!(found.quiet_since, None);
}

#[tokio::test]
async fn a_sleeping_member_is_stuck_during_its_siblings_post_worker_quiet_window() {
    let state = sleeping_state(RunOutcome::Sleeping, RunOutcome::Sleeping);
    let (daemon, mut owner, _sinks, pulls) = owner_of(&state).await;
    daemon.clock.advance(time::Duration::days(1));
    let ended = Timestamp::now(&owner.parts.clock).unwrap();
    owner.watch.requests.ended.insert(team_id(0), ended);
    owner.watch.requests.observation = Observation::Available(Asking::default());
    let found = owner.look_at_sleep(&team_id(0)).unwrap();
    let lead = owner.lead_of(&team_id(0)).unwrap();
    let context = Context {
        pulls: &pulls,
        team_id: &team_id(0),
        lead: &lead,
        found: &found,
        now: ended,
    };
    let candidate = owner
        .stuck_candidates(&team_id(0))
        .into_iter()
        .find(|candidate| candidate.task == task(2))
        .unwrap();

    assert_eq!(
        owner.step_of(&candidate, &context, &Asking::default()),
        StuckStep::WakeMember
    );
    assert_eq!(found.quiet_since, Some(ended));
}

#[tokio::test]
async fn closed_and_missing_teams_lose_their_worker_quiet_floor() {
    let state = sleeping_state(RunOutcome::Sleeping, RunOutcome::Sleeping);
    let (_daemon, mut owner, _sinks, _pulls) = owner_of(&state).await;
    owner.watch.requests.ended = HashMap::from([(team_id(0), at(2)), (team_id(1), at(3))]);
    owner.drop_closed_waits();
    assert_eq!(owner.watch.requests.ended, HashMap::from([(team_id(0), at(2))]));
    owner.closed.insert(team_id(0));
    owner.drop_closed_waits();
    assert_eq!(owner.watch.requests.ended, HashMap::new());
}

// Rule: once the gate of a sleeping member is answered, the usual steps start from the gate's answer, not from the end
// of the member's run.
#[tokio::test]
async fn a_member_is_looked_at_again_after_its_gate_answered() {
    let state = sleeping_state(RunOutcome::Sleeping, RunOutcome::Sleeping);
    let (daemon, mut owner, _sinks, pulls) = owner_of(&state).await;
    worker_running(&mut owner);
    let run_end = at(2);
    let answered = at(2 + 4 * 60);
    owner.shift_tracking.gate_spans.insert(
        task(2),
        vec![agent_core::decide::round_limit::HumanWait {
            asked_at: run_end,
            answered_at: Some(answered),
        }],
    );
    let team = team_id(0);
    let found = owner.look_at_sleep(&team).unwrap();
    let lead = owner.lead_of(&team).unwrap();
    let candidate = owner
        .stuck_candidates(&team)
        .into_iter()
        .find(|candidate| candidate.task == task(2))
        .unwrap();
    let step_at = |now: Timestamp| {
        let context = Context {
            pulls: &pulls,
            team_id: &team,
            lead: &lead,
            found: &found,
            now,
        };
        owner.step_of(&candidate, &context, &Asking::default())
    };

    // Four minutes after the gate's answer, eight minutes after the run ended.
    daemon.clock.advance(time::Duration::seconds(2 + 8 * 60));
    assert_eq!(step_at(Timestamp::now(&owner.parts.clock).unwrap()), StuckStep::Nothing);

    // One second short of the five minutes a member may sleep after the gate's answer.
    daemon.clock.advance(time::Duration::seconds(59));
    assert_eq!(step_at(Timestamp::now(&owner.parts.clock).unwrap()), StuckStep::Nothing);

    daemon.clock.advance(time::Duration::seconds(1));
    assert_eq!(
        step_at(Timestamp::now(&owner.parts.clock).unwrap()),
        StuckStep::WakeMember
    );
}
