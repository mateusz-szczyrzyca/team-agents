use agent_core::ids::{ItemId, RoundId};
use agent_core::state::{ItemPhase, NewRun, RoundEnd, State};
use agent_core::state::{PrNumber, PullRequest};
use std::num::NonZeroU32;

use super::{OwnerError, open_rounds_of, rounds_for};
use crate::daemon::team::Why;
use crate::fixtures::{at, run, solo_state, task, team_id, team_state};

/// The ID of the sample round number `n`.
fn round(n: u32) -> RoundId {
    format!("round-20261111-1530{n:02}-q1w2").parse().unwrap()
}

#[test]
fn the_open_rounds_of_a_team_are_its_rounds_that_have_not_ended_oldest_first() {
    let mut state = solo_state();
    let team = team_id(0);
    let first: ItemId = "1.1".parse().unwrap();
    let second: ItemId = "1.2".parse().unwrap();
    state.open_round(&team, round(1), Some(first), at(1)).unwrap();
    state.open_round(&team, round(2), Some(second), at(2)).unwrap();
    state.close_round(&round(1), at(3), RoundEnd::Abandoned).unwrap();

    let open = open_rounds_of(&state, &team).unwrap();

    assert_eq!(open, vec![(round(2), Some(second))]);
}

#[test]
fn a_team_without_rounds_has_no_open_round() {
    let state = solo_state();

    let open = open_rounds_of(&state, &team_id(0)).unwrap();

    assert_eq!(open, Vec::new());
}

#[test]
fn a_team_that_is_not_in_the_state_is_lost_and_not_a_team_without_rounds() {
    let state = solo_state();

    let err = open_rounds_of(&state, &team_id(7)).unwrap_err();

    assert!(matches!(err, OwnerError::LostTeam { team } if team == team_id(7)));
}

/// The team of `team_state`: round 1 of item 1.1 closed, item 1.2 open in round 2 with `claude-1` working on it, and
/// the coordinator (task 1) and `claude-1` (task 2) each with one finished run that worked for `previous`.
fn after_the_first_item_merged(previous: [u32; 2]) -> State {
    let mut state = team_state();
    let team = team_id(0);
    state
        .open_round(&team, round(1), Some("1.1".parse().unwrap()), at(1))
        .unwrap();
    state
        .open_round(&team, round(2), Some("1.2".parse().unwrap()), at(2))
        .unwrap();
    state.close_round(&round(1), at(3), RoundEnd::Abandoned).unwrap();
    state
        .team_mut(&team)
        .unwrap()
        .advance_item(
            "1.2".parse().unwrap(),
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/item-1-2".parse().unwrap(),
            },
        )
        .unwrap();
    for (n, previous) in [(1, previous[0]), (2, previous[1])] {
        state
            .team_mut(&team)
            .unwrap()
            .begin_run(
                &task(n),
                NewRun {
                    id: run(n),
                    at: at(4),
                    session: None,
                    rounds: vec![round(previous)],
                },
            )
            .unwrap();
    }
    state
}

#[test]
fn a_coordinators_follow_up_run_works_for_the_rounds_open_then_and_not_for_a_closed_one() {
    let state = after_the_first_item_merged([1, 1]);

    let rounds = rounds_for(&state, &task(1), Some(&Why::AskHuman)).unwrap();

    assert_eq!(rounds, vec![round(2)]);
}

#[test]
fn a_members_follow_up_run_drops_its_closed_round_and_takes_its_items_round() {
    let state = after_the_first_item_merged([1, 1]);

    let rounds = rounds_for(&state, &task(2), Some(&Why::AskHuman)).unwrap();

    assert_eq!(rounds, vec![round(2)]);
}

#[test]
fn a_follow_up_run_while_its_round_is_open_keeps_it() {
    let state = after_the_first_item_merged([2, 2]);

    let member = rounds_for(&state, &task(2), Some(&Why::AskHuman)).unwrap();
    let coordinator = rounds_for(&state, &task(1), Some(&Why::AskHuman)).unwrap();

    assert_eq!((member, coordinator), (vec![round(2)], vec![round(2)]));
}

#[test]
fn a_coordinators_follow_up_run_also_records_a_round_opened_since_its_previous_run() {
    let mut state = team_state();
    let team = team_id(0);
    state
        .open_round(&team, round(1), Some("1.1".parse().unwrap()), at(1))
        .unwrap();
    for n in [1, 2] {
        state
            .team_mut(&team)
            .unwrap()
            .begin_run(
                &task(n),
                NewRun {
                    id: run(n),
                    at: at(2),
                    session: None,
                    rounds: vec![round(1)],
                },
            )
            .unwrap();
    }
    state
        .open_round(&team, round(2), Some("1.2".parse().unwrap()), at(3))
        .unwrap();

    let coordinator = rounds_for(&state, &task(1), Some(&Why::AskHuman)).unwrap();
    let member = rounds_for(&state, &task(2), Some(&Why::AskHuman)).unwrap();

    assert_eq!((coordinator, member), (vec![round(1), round(2)], vec![round(1)]));
}

#[test]
fn a_restart_after_a_closed_delivery_starts_fresh_work_and_does_not_continue_the_rounds_still_open() {
    let mut state = team_state();
    let team = team_id(0);
    state
        .open_round(&team, round(1), Some("1.2".parse().unwrap()), at(1))
        .unwrap();
    state
        .open_round(&team, round(3), Some("1.1".parse().unwrap()), at(1))
        .unwrap();
    {
        let mut team = state.team_mut(&team).unwrap();
        team.advance_item(
            "1.2".parse().unwrap(),
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/item-1-2".parse().unwrap(),
            },
        )
        .unwrap();
        team.deliver_round_with_pr(
            &round(1),
            PullRequest {
                number: PrNumber::new(NonZeroU32::new(7).unwrap()),
                branch: "agents/claude-1/item-1-2".parse().unwrap(),
                opened_at: at(2),
            },
        )
        .unwrap();
        team.end_delivery(&round(1), at(3)).unwrap();
        team.begin_run(
            &task(2),
            NewRun {
                id: run(2),
                at: at(4),
                session: None,
                rounds: vec![round(1), round(3)],
            },
        )
        .unwrap();
    }
    state
        .open_round(&team, round(2), Some("1.2".parse().unwrap()), at(5))
        .unwrap();

    let rounds = rounds_for(&state, &task(2), None).unwrap();

    assert_eq!(rounds, vec![round(2)]);
}
