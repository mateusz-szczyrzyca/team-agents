//! Completion belongs to the round, even after an unrelated message wakes its holder.

use agent_core::config::PublicationMode;
use agent_core::decide::wait::Obligation;
use agent_core::ids::{RoundId, TeamId};
use agent_core::state::{ItemPhase, NewRun, RunEnd, State};
use agent_core::status::{RunOutcome, TaskStatus};

use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{at, run, task, team_id, team_state};

/// The item round with its coordinator and member both finished.
fn completed_round() -> (State, TeamId, RoundId) {
    let mut state = team_state();
    let team_id = team_id(0);
    let mut team = state.remove_team(&team_id).unwrap();
    team.record_publication(PublicationMode::PerItem);
    state.insert_team(team).unwrap();
    let round: RoundId = "round-20261229-140000-done".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id).unwrap();
        team.open_round(round.clone(), Some("1.1".parse().unwrap()), at(10))
            .unwrap();
        team.advance_item(
            "1.1".parse().unwrap(),
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/item".parse().unwrap(),
            },
        )
        .unwrap();
    }
    for number in [1, 2] {
        append_run(
            &mut state,
            &team_id,
            number,
            number,
            vec![round.clone()],
            RunOutcome::Done,
        );
    }
    (state, team_id, round)
}

/// Appends a completed run using the real state transitions, without a model process.
fn append_run(state: &mut State, team: &TeamId, member: u32, number: u32, rounds: Vec<RoundId>, outcome: RunOutcome) {
    let mut team = state.team_mut(team).unwrap();
    team.begin_run(
        &task(member),
        NewRun {
            id: run(number),
            at: at(number * 10 + 20),
            session: None,
            rounds,
        },
    )
    .unwrap();
    let (_, mut member) = team.find_mut(&task(member)).unwrap();
    if member.status() == TaskStatus::Waiting {
        member.transition(TaskStatus::Queued).unwrap();
    }
    member.transition(TaskStatus::Running).unwrap();
    member
        .end_run(at(number * 10 + 21), RunEnd::Reported { outcome })
        .unwrap();
    member.transition(TaskStatus::Waiting).unwrap();
}

/// The owner's scheduling obligation for the sample round.
async fn obligation(state: &State, team: &TeamId, round: &RoundId) -> Option<Obligation> {
    let daemon = Daemon::new(state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let found = owner.parts.state.team(team).unwrap();
    owner.round_obligation(found, found.round(round).unwrap())
}

#[tokio::test]
async fn a_sleeping_run_for_another_message_keeps_the_members_done() {
    let (mut state, team, round) = completed_round();
    // Neither message run works on this round, including the coordinator's last run.
    append_run(&mut state, &team, 1, 3, vec![], RunOutcome::Sleeping);
    append_run(&mut state, &team, 2, 4, vec![], RunOutcome::Sleeping);

    assert_eq!(obligation(&state, &team, &round).await, None);
}

#[tokio::test]
async fn a_send_back_after_the_done_asks_for_a_new_done() {
    let (mut state, team, round) = completed_round();
    append_run(&mut state, &team, 2, 3, vec![round.clone()], RunOutcome::Sleeping);
    assert_eq!(obligation(&state, &team, &round).await, None);

    state
        .team_mut(&team)
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .record_rejection("Add the missing case".to_owned(), at(51))
        .unwrap();
    assert_eq!(
        obligation(&state, &team, &round).await,
        Some(Obligation::LeadCorrection)
    );

    append_run(&mut state, &team, 2, 4, vec![round.clone()], RunOutcome::Done);
    assert_eq!(obligation(&state, &team, &round).await, None);
}

#[tokio::test]
async fn the_round_goes_on_after_a_done_followed_by_a_sleep() {
    use agent_core::state::{MergeMode, Timestamp};

    use super::rig::{ONE, Rig, git, investigator, normal};

    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\npublication = \"per-item\"\n"),
    )
    .unwrap();
    let secrets = std::fs::read(rig.home.secrets_file()).unwrap();
    rig.remove_token();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    rig.stop().await.unwrap();
    let head = git(&rig.worktree(&tasks[0]), &["rev-parse", "HEAD"]);
    let mut state = rig.state();
    let round = state
        .team(&team)
        .unwrap()
        .round_of("1.1".parse().unwrap())
        .unwrap()
        .id()
        .clone();
    // Reproduce the persisted state after a message-only run, before the next daemon look.
    let now = Timestamp::now(rig.clock_of()).unwrap();
    {
        let mut found = state.team_mut(&team).unwrap();
        found
            .begin_run(
                &tasks[0],
                NewRun {
                    id: "run-20261229-150000-msg1".parse().unwrap(),
                    at: now,
                    session: None,
                    rounds: vec![],
                },
            )
            .unwrap();
        let (_, mut member) = found.find_mut(&tasks[0]).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member
            .end_run(
                now,
                RunEnd::Reported {
                    outcome: RunOutcome::Sleeping,
                },
            )
            .unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    assert_eq!(obligation(&state, &team, &round).await, None);
    std::fs::write(rig.home.state_file(), serde_json::to_string_pretty(&state).unwrap()).unwrap();
    std::fs::write(rig.home.secrets_file(), secrets).unwrap();
    std::fs::set_permissions(
        rig.home.secrets_file(),
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    rig.start().await;
    let published = rig
        .item_where("1.1", "published without another member run", |phase| {
            matches!(phase, ItemPhase::InReview { .. })
        })
        .await;
    rig.stop().await.unwrap();

    let ItemPhase::InReview { pr, .. } = published
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .phase()
    else {
        panic!("the finished item was not published");
    };
    assert_eq!(rig.remote_tip(pr.branch.as_str()), head);
    assert_eq!(published.find_task(&tasks[0]).unwrap().member.runs().len(), 2);
}

#[tokio::test]
async fn a_done_before_the_item_was_sent_back_does_not_finish_the_correction() {
    for (sent_back, expected) in [(40, None), (41, Some(Obligation::LeadCorrection))] {
        let (mut state, team, round) = completed_round();
        state
            .team_mut(&team)
            .unwrap()
            .item_mut("1.1".parse().unwrap())
            .unwrap()
            .record_rejection("Add the missing case".to_owned(), at(sent_back))
            .unwrap();

        assert_eq!(
            obligation(&state, &team, &round).await,
            expected,
            "sent back at {sent_back}"
        );
    }
}

#[tokio::test]
async fn a_done_for_another_round_does_not_finish_the_correction() {
    // Test that a DONE run belonging to another round (or no round) does not clear the LeadCorrection obligation.
    for rounds in [
        Vec::<RoundId>::new(),
        vec!["round-20261229-150000-else".parse().unwrap()],
    ] {
        let (mut state, team, round) = completed_round();
        // Record a rejection on the item, simulating a missing correction.
        state
            .team_mut(&team)
            .unwrap()
            .item_mut("1.1".parse().unwrap())
            .unwrap()
            .record_rejection("Still missing the correction".to_owned(), at(41))
            .unwrap();
        for other_round in &rounds {
            state
                .team_mut(&team)
                .unwrap()
                .open_round(other_round.clone(), Some("1.2".parse().unwrap()), at(42))
                .unwrap();
        }
        // Append a DONE run for member 2 in the given round context.
        append_run(&mut state, &team, 2, 3, rounds.clone(), RunOutcome::Done);
        // The obligation should still require a LeadCorrection.
        assert_eq!(
            obligation(&state, &team, &round).await,
            Some(Obligation::LeadCorrection)
        );
    }
}
