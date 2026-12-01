//! Shift boundaries, role exclusions, candidate availability and stable rotation.

use super::*;
use crate::kinds::Role;
use crate::state::fixtures::*;
use crate::state::{Crew, ItemPhase, MergeMode, NewRun, RunEnd, TeamMembers};
use crate::status::TaskStatus;

/// A working lead on a round whose PR is already open.
fn setup(solo: bool, pull_request: bool) -> State {
    let crew = if solo {
        Crew::solo(member(1, normal("codex-1"))).unwrap()
    } else {
        Crew::team(TeamMembers {
            coordinator: member(1, normal("codex-1")),
            members: vec![member(2, normal("claude-1")), member(3, normal("gemini-1"))],
            workers: vec![member(4, worker("worker-1"))],
        })
        .unwrap()
    };
    let mut team = Team::new(team_id(1), repo(), at(0), MergeMode::Autopilot, list(), crew);
    team.open_round(round_id(1), Some(item("1.2")), at(0)).unwrap();
    team.advance_item(
        item("1.2"),
        ItemPhase::InProgress {
            assignee: agent("codex-1"),
            branch: branch("agents/codex-1/item-1-2"),
        },
    )
    .unwrap();
    if pull_request {
        team.deliver_round_with_pr(&round_id(1), pr(7)).unwrap();
    }
    team.begin_run(
        &task(1),
        NewRun {
            id: run(1),
            at: at(0),
            session: None,
            rounds: vec![round_id(1)],
        },
    )
    .unwrap();
    team.find_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// Evaluate one task at a chosen clock value.
fn check(state: &State, number: u32, minutes: u32, seconds: u32) -> ShiftCheck {
    let replacements = [agent("codex-1"), agent("claude-1"), agent("gemini-1")];
    shift_target(
        &task(number),
        state.team(&team_id(1)).unwrap(),
        state,
        &ShiftLimits {
            lead_shift_minutes: minutes,
            now: at(seconds),
            replacement_agents: &replacements,
        },
    )
}

/// Occupy a candidate without changing the lead's run.
fn busy(state: &mut State, number: u32) {
    state
        .find_task_mut(&task(number))
        .unwrap()
        .1
        .begin_run(run(number), at(0), None)
        .unwrap();
    state
        .find_task_mut(&task(number))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
}

/// Give an excluded role enough running work on a PR round to otherwise be due.
fn work_on_round(state: &mut State, number: u32) {
    state
        .team_mut(&team_id(1))
        .unwrap()
        .begin_run(
            &task(number),
            NewRun {
                id: run(number),
                at: at(0),
                session: None,
                rounds: vec![round_id(1)],
            },
        )
        .unwrap();
}

#[test]
fn not_due_at_119_due_at_120() {
    let state = setup(false, true);
    assert_eq!(check(&state, 1, 120, 119 * 60), ShiftCheck::NotDue);
    assert_eq!(check(&state, 1, 120, 120 * 60), ShiftCheck::To(agent("claude-1")));
}

#[test]
fn not_due_when_zero() {
    assert_eq!(check(&setup(false, true), 1, 0, 7200), ShiftCheck::NotDue);
}
#[test]
fn not_due_for_member_task() {
    let mut state = setup(false, true);
    work_on_round(&mut state, 2);
    assert_eq!(check(&state, 2, 120, 7200), ShiftCheck::NotDue);
}
#[test]
fn not_due_for_worker_task() {
    let mut state = setup(false, true);
    work_on_round(&mut state, 4);
    assert_eq!(check(&state, 4, 120, 7200), ShiftCheck::NotDue);
}
#[test]
fn not_due_for_reviewer_task() {
    let mut state = setup(false, true);
    state.add_reviewer(&team_id(1), member(5, inv("inv-codex"))).unwrap();
    work_on_round(&mut state, 5);
    assert_eq!(state.find_task(&task(5)).unwrap().role, Role::Reviewer);
    assert_eq!(check(&state, 5, 120, 7200), ShiftCheck::NotDue);
}

/// Stop a lead in a status that must never be interrupted by a shift.
fn inactive(status: TaskStatus) -> State {
    let mut state = setup(false, true);
    let mut lead = state.find_task_mut(&task(1)).unwrap().1;
    lead.end_run(at(7200), RunEnd::Stopped).unwrap();
    lead.transition(status).unwrap();
    state
}
#[test]
fn not_due_when_paused() {
    assert_eq!(check(&inactive(TaskStatus::Paused), 1, 120, 7200), ShiftCheck::NotDue);
}
#[test]
fn not_due_when_done() {
    assert_eq!(check(&inactive(TaskStatus::Done), 1, 120, 7200), ShiftCheck::NotDue);
}
#[test]
fn not_due_without_pull_request() {
    assert_eq!(check(&setup(false, false), 1, 120, 7200), ShiftCheck::NotDue);
}

#[test]
fn b_busy_goes_to_c() {
    let mut state = setup(false, true);
    busy(&mut state, 2);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("gemini-1")));
}
#[test]
fn all_busy_is_none_free() {
    let mut state = setup(false, true);
    busy(&mut state, 2);
    busy(&mut state, 3);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::NoneFree);
}
#[test]
fn team_worker_is_skipped() {
    let mut state = setup(false, true);
    busy(&mut state, 2);
    busy(&mut state, 3);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::NoneFree);
}
#[test]
fn candidate_waiting_for_answers_is_skipped() {
    let mut state = setup(false, true);
    busy(&mut state, 2);
    let mut candidate = state.find_task_mut(&task(2)).unwrap().1;
    candidate.end_run(at(1), RunEnd::Stopped).unwrap();
    candidate.transition(TaskStatus::Questions).unwrap();
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("gemini-1")));
}
#[test]
fn solo_goes_to_next_free_replacement_agent() {
    let state = setup(true, true);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("claude-1")));
}
#[test]
fn solo_skips_agent_of_another_open_team() {
    let mut state = setup(true, true);
    let mut other = team_of(2, 10);
    other
        .find_mut(&task(11))
        .unwrap()
        .1
        .held_task(normal("claude-1"), at(0));
    state.insert_team(other).unwrap();
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("gemini-1")));
}
#[test]
fn solo_skips_provider_refused_agent() {
    let mut state = setup(true, true);
    state.keep_refused_until(agent("claude-1"), at(8000));
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("gemini-1")));
}
#[test]
fn accumulated_and_running_work_are_added() {
    let mut state = setup(false, true);
    let mut lead = state.find_task_mut(&task(1)).unwrap().1;
    lead.end_run(at(3600), RunEnd::Stopped).unwrap();
    state
        .team_mut(&team_id(1))
        .unwrap()
        .begin_run(
            &task(1),
            NewRun {
                id: run(6),
                at: at(4000),
                session: None,
                rounds: vec![round_id(1)],
            },
        )
        .unwrap();
    assert_eq!(check(&state, 1, 120, 7599), ShiftCheck::NotDue);
    assert_eq!(check(&state, 1, 120, 7600), ShiftCheck::To(agent("claude-1")));
}
#[test]
fn circle_a_b_c_a() {
    let mut state = setup(false, true);
    for (n, (next, target_task)) in [("claude-1", 2), ("gemini-1", 3), ("codex-1", 2)]
        .into_iter()
        .enumerate()
    {
        let seconds = u32::try_from(n + 1).unwrap() * 7200;
        assert_eq!(check(&state, 1, 120, seconds), ShiftCheck::To(agent(next)));
        let previous = state.find_task(&task(1)).unwrap().member.agent().clone();
        state
            .find_task_mut(&task(1))
            .unwrap()
            .1
            .end_run(at(seconds), RunEnd::Stopped)
            .unwrap();
        state
            .find_task_mut(&task(1))
            .unwrap()
            .1
            .held_task(normal(next), at(seconds));
        state
            .find_task_mut(&task(target_task))
            .unwrap()
            .1
            .held_task(previous, at(seconds));
        state
            .team_mut(&team_id(1))
            .unwrap()
            .begin_run(
                &task(1),
                NewRun {
                    id: run(u32::try_from(n + 10).unwrap()),
                    at: at(seconds),
                    session: None,
                    rounds: vec![round_id(1)],
                },
            )
            .unwrap();
    }
}

#[test]
fn solo_skips_agent_holding_another_open_solo_task() {
    let mut state = setup(true, true);
    let other = Team::new(
        team_id(2),
        repo(),
        at(0),
        MergeMode::Autopilot,
        list(),
        Crew::solo(member(10, normal("claude-1"))).unwrap(),
    );
    assert_eq!(other.find(&task(10)).unwrap().1.status(), TaskStatus::Queued);
    state.insert_team(other).unwrap();
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("gemini-1")));
}

#[test]
fn ended_run_pr_does_not_authorize_a_new_assigned_round_without_pr() {
    let mut state = setup(true, true);
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .end_run(at(7200), RunEnd::Stopped)
        .unwrap();
    let mut team = state.team_mut(&team_id(1)).unwrap();
    team.open_round(round_id(2), Some(item("2.1")), at(7200)).unwrap();
    team.advance_item(
        item("2.1"),
        ItemPhase::InProgress {
            assignee: agent("codex-1"),
            branch: branch("agents/codex-1/item-2-1"),
        },
    )
    .unwrap();
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::NotDue);
}

/// The lead's item 1.2 has its PR; a newer round 2 for item 2.1 is assigned to `assignee`, and the lead's run records both.
fn lead_with_a_newer_round_assigned_to(assignee: &str) -> State {
    let mut state = setup(false, true);
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .end_run(at(0), RunEnd::Stopped)
        .unwrap();
    let mut team = state.team_mut(&team_id(1)).unwrap();
    team.open_round(round_id(2), Some(item("2.1")), at(0)).unwrap();
    team.advance_item(
        item("2.1"),
        ItemPhase::InProgress {
            assignee: agent(assignee),
            branch: branch("agents/other/item-2-1"),
        },
    )
    .unwrap();
    team.begin_run(
        &task(1),
        NewRun {
            id: run(10),
            at: at(0),
            session: None,
            rounds: vec![round_id(1), round_id(2)],
        },
    )
    .unwrap();
    state
}

#[test]
fn a_coordinators_reviewed_pr_is_due_while_a_member_works_on_a_newer_round() {
    let state = lead_with_a_newer_round_assigned_to("claude-1");
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("claude-1")));
}

#[test]
fn the_leads_own_newer_round_without_pr_still_blocks_the_shift() {
    let state = lead_with_a_newer_round_assigned_to("codex-1");
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::NotDue);
}

/// The lead's item 1.2 has a PR when `lead_pull_request` is set; a newer round 2 for item 2.1 is being fixed by
/// `assignee` after a review asked for changes, and the lead's run records both rounds.
fn lead_with_a_newer_round_fixed_by(assignee: &str, lead_pull_request: bool) -> State {
    let mut state = setup(false, lead_pull_request);
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .end_run(at(0), RunEnd::Stopped)
        .unwrap();
    let mut team = state.team_mut(&team_id(1)).unwrap();
    team.open_round(round_id(2), Some(item("2.1")), at(0)).unwrap();
    let pull = pr(8);
    let mut progress = team.item_mut(item("2.1")).unwrap();
    progress
        .advance(ItemPhase::InProgress {
            assignee: agent(assignee),
            branch: pull.branch.clone(),
        })
        .unwrap();
    progress
        .advance(ItemPhase::InReview {
            pr: pull.clone(),
            reviews: vec![review(
                "inv-codex",
                21,
                crate::state::ReviewOutcome::Submitted {
                    verdict: crate::status::ReviewVerdict::RequestChanges,
                    at: at(30),
                },
            )],
        })
        .unwrap();
    progress
        .advance(ItemPhase::Fixing {
            assignee: agent(assignee),
            branch: pull.branch.clone(),
            pr: pull,
        })
        .unwrap();
    team.begin_run(
        &task(1),
        NewRun {
            id: run(10),
            at: at(0),
            session: None,
            rounds: vec![round_id(1), round_id(2)],
        },
    )
    .unwrap();
    state
}

#[test]
fn a_members_newer_round_being_fixed_does_not_stand_for_the_leads_round_without_pr() {
    let state = lead_with_a_newer_round_fixed_by("claude-1", false);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::NotDue);
}

#[test]
fn a_coordinators_reviewed_pr_is_due_while_a_member_fixes_a_newer_round() {
    let state = lead_with_a_newer_round_fixed_by("claude-1", true);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("claude-1")));
}

#[test]
fn the_leads_own_newer_round_being_fixed_counts_as_its_pull_request() {
    let state = lead_with_a_newer_round_fixed_by("codex-1", false);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("claude-1")));
}

#[test]
fn format_span_formats_hours_and_minutes_correctly() {
    use super::format_span;

    assert_eq!(format_span(0), "0m");
    assert_eq!(format_span(45), "45m");
    assert_eq!(format_span(60), "1h");
    assert_eq!(format_span(100), "1h40m");
    assert_eq!(format_span(120), "2h");
    assert_eq!(format_span(150), "2h30m");
}

#[test]
fn solo_shift_skips_its_own_idle_reviewer() {
    let mut state = setup(true, true);
    state.add_reviewer(&team_id(1), member(5, inv("inv-codex"))).unwrap();
    let replacements = [agent("codex-1"), agent("inv-codex"), agent("gemini-1")];
    assert_eq!(
        shift_target(
            &task(1),
            state.team(&team_id(1)).unwrap(),
            &state,
            &ShiftLimits {
                lead_shift_minutes: 120,
                now: at(7200),
                replacement_agents: &replacements
            }
        ),
        ShiftCheck::To(agent("gemini-1"))
    );
}

#[test]
fn paused_member_is_skipped_for_the_next_free_member() {
    let mut state = setup(false, true);
    busy(&mut state, 2);
    let mut member = state.find_task_mut(&task(2)).unwrap().1;
    member.end_run(at(1), RunEnd::Stopped).unwrap();
    member.transition(TaskStatus::Paused).unwrap();
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("gemini-1")));
    assert_eq!(state.find_task(&task(1)).unwrap().member.status(), TaskStatus::Running);
}

#[test]
fn stopped_and_failed_leads_are_not_shifted() {
    for status in [TaskStatus::Stopped, TaskStatus::Failed] {
        let state = inactive(status);
        assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::NotDue);
    }
}

/// Another team (number `n`, tasks from `first_task`) whose member task `first_task + 1` is held by `name`, brought
/// to `status`; `run_going` leaves the holder's run open there.
fn held_elsewhere(n: u32, first_task: u32, name: &str, status: TaskStatus, run_going: bool) -> Team {
    let mut other = team_of(n, first_task);
    let number = first_task + 1;
    let mut held = other.find_mut(&task(number)).unwrap().1;
    held.held_task(normal(name), at(0));
    if status == TaskStatus::Queued {
        return other;
    }
    held.begin_run(run(number), at(0), None).unwrap();
    held.transition(TaskStatus::Running).unwrap();
    if !run_going {
        held.end_run(at(1), RunEnd::Stopped).unwrap();
    }
    if status != TaskStatus::Running {
        held.transition(status).unwrap();
    }
    other
}

/// The solo setup with `claude-1` held elsewhere in `status`.
fn solo_with_claude_elsewhere(status: TaskStatus, run_going: bool) -> State {
    let mut state = setup(true, true);
    state
        .insert_team(held_elsewhere(2, 10, "claude-1", status, run_going))
        .unwrap();
    state
}

#[test]
fn solo_takes_agent_whose_task_in_another_team_is_stopped() {
    let state = solo_with_claude_elsewhere(TaskStatus::Stopped, false);
    assert_eq!(state.find_task(&task(10)).unwrap().member.status(), TaskStatus::Queued);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("claude-1")));
}

#[test]
fn solo_takes_agent_whose_task_in_another_team_is_failed() {
    let state = solo_with_claude_elsewhere(TaskStatus::Failed, false);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("claude-1")));
}

#[test]
fn solo_takes_agent_of_a_finished_team() {
    let mut other = held_elsewhere(2, 10, "claude-1", TaskStatus::Stopped, false);
    for number in [10, 12] {
        let mut done = other.find_mut(&task(number)).unwrap().1;
        done.transition(TaskStatus::Running).unwrap();
        done.transition(TaskStatus::Done).unwrap();
    }
    let mut state = setup(true, true);
    state.insert_team(other).unwrap();
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("claude-1")));
}

#[test]
fn solo_skips_agent_waiting_in_another_team() {
    let state = solo_with_claude_elsewhere(TaskStatus::Waiting, false);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("gemini-1")));
}

#[test]
fn solo_skips_agent_with_questions_in_another_team() {
    let state = solo_with_claude_elsewhere(TaskStatus::Questions, false);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("gemini-1")));
}

#[test]
fn solo_skips_agent_paused_in_another_team() {
    let state = solo_with_claude_elsewhere(TaskStatus::Paused, false);
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("gemini-1")));
}

#[test]
fn solo_skips_stopped_agent_with_a_run_going() {
    let state = solo_with_claude_elsewhere(TaskStatus::Stopped, true);
    assert!(state.find_task(&task(11)).unwrap().member.current_run().is_some());
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("gemini-1")));
}

#[test]
fn stopped_agent_elsewhere_and_all_others_live_is_none_free() {
    let mut state = solo_with_claude_elsewhere(TaskStatus::Stopped, false);
    state
        .insert_team(held_elsewhere(3, 20, "gemini-1", TaskStatus::Waiting, false))
        .unwrap();
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::To(agent("claude-1")));

    let mut state = solo_with_claude_elsewhere(TaskStatus::Running, true);
    state
        .insert_team(held_elsewhere(3, 20, "gemini-1", TaskStatus::Waiting, false))
        .unwrap();
    assert_eq!(check(&state, 1, 120, 7200), ShiftCheck::NoneFree);
}

/// Evaluate one task at 120 worked minutes with `unavailable` agents that take nothing new.
fn check_except(state: &State, number: u32, unavailable: &[AgentName]) -> ShiftCheck {
    let replacements = [agent("codex-1"), agent("claude-1"), agent("gemini-1")];
    shift_target_except(
        &task(number),
        state.team(&team_id(1)).unwrap(),
        state,
        &ShiftLimits {
            lead_shift_minutes: 120,
            now: at(7200),
            replacement_agents: &replacements,
        },
        unavailable,
    )
}

// #490: a solo lead's shift skips an agent whose account is paused and takes the next replacement.
#[test]
fn solo_shift_skips_an_unavailable_replacement() {
    let state = setup(true, true);
    assert_eq!(check_except(&state, 1, &[]), ShiftCheck::To(agent("claude-1")));
    assert_eq!(
        check_except(&state, 1, &[agent("claude-1")]),
        ShiftCheck::To(agent("gemini-1"))
    );
}

// #490: a coordinator's shift skips a member whose account is paused.
#[test]
fn coordinator_shift_skips_an_unavailable_member() {
    let state = setup(false, true);
    assert_eq!(
        check_except(&state, 1, &[agent("claude-1")]),
        ShiftCheck::To(agent("gemini-1"))
    );
}

// #490: when every other agent is unavailable, nobody is free and the holder keeps the task.
#[test]
fn every_candidate_unavailable_is_none_free() {
    let unavailable = [agent("claude-1"), agent("gemini-1")];
    assert_eq!(check_except(&setup(true, true), 1, &unavailable), ShiftCheck::NoneFree);
    assert_eq!(check_except(&setup(false, true), 1, &unavailable), ShiftCheck::NoneFree);
}
