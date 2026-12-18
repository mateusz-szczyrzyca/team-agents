//! The takeover cap counts the hand-overs of the round a task holds now: a member taken over on an earlier round is not
//! past the cap of a later one. Past the cap a member's work goes to its lead (#630); a solo task fails and the human is
//! asked.

use agent_core::config::PublicationMode;
use agent_core::decide::ladder::Trouble;
use agent_core::ids::RoundId;
use agent_core::kinds::Role;
use agent_core::state::{Crew, Member, MergeMode, NewRun, RoundEnd, RunEnd, State, TaskListText, Team, TeamMembers};

use super::{Takeover, handed_over};
use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::fixtures::{at, member, normal, repo, run, solo_state, task, team_id};

/// The round the member of [`pair_state`] works for.
fn round() -> RoundId {
    "round-20261111-193900-p7w3".parse().unwrap()
}

/// [`pair_state`] in which the member (task 2, `claude-2`) was handed over once by the harness at `handed` and then
/// ran for [`round`], which was opened at `opened`; the run has ended. Times are seconds from [`at`].
fn taken_over_for_round(handed: u32, opened: u32) -> State {
    let mut state = pair_state();
    state.hand_over_task(&task(2), normal("claude-9"), at(handed)).unwrap();
    state.open_round(&team_id(0), round(), None, at(opened)).unwrap();
    state
        .begin_run(
            &task(2),
            NewRun {
                id: run(2),
                at: at(10),
                session: None,
                rounds: vec![round()],
            },
        )
        .unwrap();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .end_run(at(20), RunEnd::Stopped)
        .unwrap();
    state
}

/// The daemon of `state`, whose `[replacement]` names `claude-3`, a normal agent outside the teams, as the one agent that
/// may take the work over; one takeover per task, as the cap.
fn daemon_for(state: &State) -> Daemon {
    let daemon = Daemon::new(state, None);
    std::fs::write(
        daemon.home.config_file(),
        "[agents.claude-1]\ncli = \"claude\"\n[agents.claude-2]\ncli = \"claude\"\n\
         [agents.claude-3]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\", \"claude-2\", \"claude-3\"]\n\
         [binaries]\nclaude = \"fake\"\n[replacement]\nagents = [\"claude-3\"]\nbusy_after = 1\nreplacements = 1\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    daemon
}

// Rule: a member taken over once on an earlier round is not past the cap of the round it works for now, so another
// agent of `[replacement]` takes the task over.
#[tokio::test]
async fn a_member_taken_over_before_its_round_goes_to_a_replacement() {
    let daemon = daemon_for(&taken_over_for_round(1, 2));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let takeover = owner.take_over(&task(2), Role::Member, Trouble::RoundOverdue).unwrap();

    assert_eq!(takeover, Takeover::Agent);
    assert_eq!(
        owner.parts.state.find_task(&task(2)).unwrap().member.agent().name(),
        "claude-3"
    );
}

// Rule: a member taken over once in the round it works for is past the cap; its work goes to its lead, which can take it
// (#630).
#[tokio::test]
async fn a_member_taken_over_in_its_current_round_is_given_to_its_lead() {
    let daemon = daemon_for(&taken_over_for_round(2, 1));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let takeover = owner.take_over(&task(2), Role::Member, Trouble::RoundOverdue).unwrap();

    assert_eq!(takeover, Takeover::Lead);
}

// Rule: a task that works for no open round keeps the count of its whole life: a takeover in a round that is now closed
// still uses up the replacement, so the member's work goes to its lead and not to another agent (#630).
#[tokio::test]
async fn a_member_taken_over_in_a_closed_round_is_past_the_cap_of_its_whole_life() {
    let mut state = taken_over_for_round(1, 2);
    state.close_round(&round(), at(30), RoundEnd::Abandoned).unwrap();
    let daemon = daemon_for(&state);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let takeover = owner.take_over(&task(2), Role::Member, Trouble::RoundOverdue).unwrap();

    assert_eq!(takeover, Takeover::Lead);
}

// Rule: a solo task past the cap is not given to its lead, which it has none of: it fails, as before.
#[tokio::test]
async fn a_solo_task_past_the_cap_still_fails() {
    let mut state = solo_state();
    state.hand_over_task(&task(1), normal("claude-9"), at(1)).unwrap();
    let daemon = daemon_for(&state);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let takeover = owner.take_over(&task(1), Role::Solo, Trouble::RoundOverdue).unwrap();

    assert_eq!(takeover, Takeover::Nobody);
}

/// [`taken_over_for_round`] of a per-item team: the team of [`pair_state`] with its publication set before it is inserted,
/// as a team is made by its daemon.
fn per_item_taken_over_for_round(handed: u32, opened: u32) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![Member::new(task(2), normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Fix the typo in the README.\n".to_owned()).unwrap(),
        crew,
    );
    team.record_publication(PublicationMode::PerItem);
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state.hand_over_task(&task(2), normal("claude-9"), at(handed)).unwrap();
    state.open_round(&team_id(0), round(), None, at(opened)).unwrap();
    state
        .begin_run(
            &task(2),
            NewRun {
                id: run(2),
                at: at(10),
                session: None,
                rounds: vec![round()],
            },
        )
        .unwrap();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .end_run(at(20), RunEnd::Stopped)
        .unwrap();
    state
}

/// [`daemon_for`] in which the lead, `claude-1`, runs with the sandbox `writes`, as `[agents.claude-1] sandbox`.
fn daemon_with_sandboxed_lead(state: &State) -> Daemon {
    let daemon = daemon_for(state);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    let table = "[agents.claude-1]\ncli = \"claude\"\n";
    assert!(config.contains(table), "{config}");
    let edited = config.replacen(table, &format!("{table}sandbox = \"writes\"\n"), 1);
    std::fs::write(daemon.home.config_file(), edited).unwrap();
    daemon
}

// Rule: a member past the cap of a per-item team is not given to its lead: the lead cannot write the member's worktree
// or publish its item there, so the task fails as a task with no lead does (#756).
#[tokio::test]
async fn a_member_past_the_cap_of_a_per_item_team_is_not_given_to_its_lead() {
    let daemon = daemon_for(&per_item_taken_over_for_round(2, 1));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let takeover = owner.take_over(&task(2), Role::Member, Trouble::RoundOverdue).unwrap();

    assert_eq!(takeover, Takeover::Nobody);
}

// Rule: a member past the cap whose lead runs with a sandbox is not given to that lead, which cannot write the member's
// worktree from it (#756).
#[tokio::test]
async fn a_member_past_the_cap_whose_lead_is_sandboxed_is_not_given_to_its_lead() {
    let daemon = daemon_with_sandboxed_lead(&taken_over_for_round(2, 1));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let takeover = owner.take_over(&task(2), Role::Member, Trouble::RoundOverdue).unwrap();

    assert_eq!(takeover, Takeover::Nobody);
}

// Rule: a member past the cap of an integration team whose lead runs without a sandbox still goes to its lead, which can
// take the work (#630, #756).
#[tokio::test]
async fn a_member_past_the_cap_of_an_integration_team_with_an_unsandboxed_lead_still_goes_to_its_lead() {
    let daemon = daemon_for(&taken_over_for_round(2, 1));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let takeover = owner.take_over(&task(2), Role::Member, Trouble::RoundOverdue).unwrap();

    assert_eq!(takeover, Takeover::Lead);
}

#[tokio::test]
async fn a_swap_is_logged_as_the_humans_swap() {
    use crate::daemon::owner::fixture::LogEvents;
    use tracing_subscriber::layer::SubscriberExt;

    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
    let team = team_id(0);
    let task = task(2);

    handed_over(&team, &task, "claude-2", "claude-3", Trouble::Swap);
    handed_over(&team, &task, "claude-2", "claude-3", Trouble::RoundOverdue);

    let rows = logs.named("task_handed_over");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].get("reason").map(String::as_str), Some("swap"));
    assert_eq!(
        rows[0].get("message").map(String::as_str),
        Some("a task is handed over by the human's swap")
    );
    assert_eq!(rows[1].get("reason").map(String::as_str), Some("round_overdue"));
    assert_eq!(
        rows[1].get("message").map(String::as_str),
        Some("a task whose runs went bad is handed over")
    );
}
