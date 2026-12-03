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

/// Two open review rounds, each recorded by a separate completed member run.
fn two_review_rounds() -> State {
    let mut state = team_state();
    for (n, item) in [(1, "1.1"), (2, "1.2")] {
        let item = item.parse().unwrap();
        state.open_round(&team_id(0), round(n), Some(item), at(n)).unwrap();
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/work".parse().unwrap(),
            },
        )
        .unwrap();
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: crate::fixtures::pr(n),
                reviews: vec![],
            },
        )
        .unwrap();
    }
    completed_review_run(&mut state, 2, 20, vec![round(1)]);
    completed_review_run(&mut state, 2, 21, vec![round(2)]);
    state
}

/// Records an ended run without changing its round evidence.
fn completed_review_run(state: &mut State, member: u32, n: u32, rounds: Vec<RoundId>) {
    use agent_core::state::RunEnd;
    use agent_core::status::{RunOutcome, TaskStatus};

    state
        .find_task_mut(&task(member))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(member),
            NewRun {
                id: run(n),
                at: at(n),
                session: None,
                rounds,
            },
        )
        .unwrap();
    let (_, mut found) = state.find_task_mut(&task(member)).unwrap();
    found
        .end_run(
            at(n + 1),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    found.transition(TaskStatus::Queued).unwrap();
}

#[test]
fn a_member_continuation_inherits_all_earlier_open_review_rounds() {
    let state = two_review_rounds();

    let rounds = rounds_for(&state, &task(2), None).unwrap();

    assert_eq!(rounds, vec![round(1), round(2)]);
}

#[test]
fn a_woken_member_inherits_a_review_round_before_its_latest_closed_round() {
    let mut state = two_review_rounds();
    state.close_round(&round(2), at(30), RoundEnd::Abandoned).unwrap();

    let rounds = rounds_for(&state, &task(2), Some(&Why::Woken)).unwrap();

    assert_eq!(rounds, vec![round(1)]);
}

#[test]
fn a_woken_worker_does_not_inherit_earlier_review_rounds() {
    let mut state = two_review_rounds();
    completed_review_run(&mut state, 3, 22, vec![round(1)]);

    let rounds = rounds_for(&state, &task(3), Some(&Why::Woken)).unwrap();

    assert_eq!(rounds, Vec::<RoundId>::new());
}

#[test]
fn a_woken_reviewer_does_not_inherit_earlier_review_rounds() {
    let mut state = two_review_rounds();
    completed_review_run(&mut state, 4, 22, vec![round(1)]);

    let rounds = rounds_for(&state, &task(4), Some(&Why::Woken)).unwrap();

    assert_eq!(rounds, Vec::<RoundId>::new());
}

#[test]
fn a_woken_member_does_not_inherit_a_round_reassigned_to_another_agent() {
    let mut state = team_state();
    let item = "1.1".parse().unwrap();
    state.open_round(&team_id(0), round(1), Some(item), at(1)).unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-2".parse().unwrap(),
                branch: "agents/claude-2/work".parse().unwrap(),
            },
        )
        .unwrap();
    completed_review_run(&mut state, 2, 20, vec![round(1)]);

    let rounds = rounds_for(&state, &task(2), Some(&Why::Woken)).unwrap();

    assert_eq!(rounds, Vec::<RoundId>::new());
}

#[test]
fn a_woken_member_uses_its_assigned_round_before_earlier_review_rounds() {
    let mut state = team_state();
    for (n, item) in [(1, "1.1"), (2, "1.2")] {
        let item = item.parse().unwrap();
        state.open_round(&team_id(0), round(n), Some(item), at(n)).unwrap();
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/work".parse().unwrap(),
            },
        )
        .unwrap();
        if n == 1 {
            team.advance_item(
                item,
                ItemPhase::InReview {
                    pr: crate::fixtures::pr(n),
                    reviews: vec![],
                },
            )
            .unwrap();
        }
    }
    completed_review_run(&mut state, 2, 20, vec![round(1)]);

    let rounds = rounds_for(&state, &task(2), Some(&Why::Woken)).unwrap();

    assert_eq!(rounds, vec![round(2)]);
}
