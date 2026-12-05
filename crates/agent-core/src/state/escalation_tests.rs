//! Escalation persistence, compatibility and pruning through the state's public API.

use super::fixtures::{nz, task, team_id, team_of};
use super::*;
use serde_json::{Value, json};

/// The pull request used by both teams, proving its number is scoped to its team.
fn pull() -> PrNumber {
    PrNumber::new(nz(82))
}

/// A state with two disjoint crews (tasks 1–3 and 4–6).
fn two_teams() -> State {
    let mut state = State::new();
    state.insert_team(team_of(1, 1)).unwrap();
    state.insert_team(team_of(2, 4)).unwrap();
    state
}

/// Records and checks each kind of escalation for a team's lead.
fn populate(state: &mut State, team: u32, lead: u32) {
    let escalations = state.escalations_mut();
    assert_eq!(escalations.count_send_back(task(lead)), 1);
    assert_eq!(escalations.count_send_back(task(lead)), 2);
    escalations.hold_for_human(task(lead));
    assert_eq!(escalations.count_split_refusal(task(lead)), 1);
    assert_eq!(escalations.count_asleep_wake(team_id(team)), 1);
    assert_eq!(escalations.count_head_moved(team_id(team), pull()), 1);
    assert_eq!(escalations.count_head_moved(team_id(team), pull()), 2);
    escalations.refuse_merge(team_id(team), pull());
}

/// Checks the complete record, including booleans that cannot be checked by count returns.
fn assert_populated(state: &State, team: u32, lead: u32) {
    let escalations = state.escalations();
    assert!(!escalations.is_empty());
    assert_eq!(escalations.sent_back(&task(lead)), 2);
    assert!(escalations.is_held(&task(lead)));
    assert_eq!(escalations.split_refusals(&task(lead)), 1);
    assert_eq!(escalations.asleep_wakes(&team_id(team)), 1);
    assert_eq!(escalations.head_moved(&team_id(team), pull()), 2);
    assert!(escalations.is_refused(&team_id(team), pull()));
}

#[test]
fn a_state_without_escalations_loads_and_is_written_as_before() {
    let before = include_str!("../../tests/fixtures/state-before-escalations.json");
    let state = State::from_json(before).unwrap();

    assert!(state.escalations().is_empty());
    assert_eq!(state.to_json().unwrap(), before);
    let value: Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();
    assert_eq!(value.get("escalations"), None);
    assert_eq!(value["schema_version"], crate::state::SCHEMA_VERSION);
}

#[test]
fn every_counter_survives_a_round_trip() {
    let mut state = two_teams();
    populate(&mut state, 1, 1);

    let back = State::from_json(&state.to_json().unwrap()).unwrap();

    assert_populated(&back, 1, 1);
    assert_eq!(back, state);
    assert_ne!(state, two_teams());
}

#[test]
fn a_pr_number_is_a_key_of_the_json() {
    let mut state = two_teams();
    populate(&mut state, 1, 1);
    let value: Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();

    assert_eq!(
        value["escalations"],
        json!({
            "gate_sent_back": { task(1).to_string(): 2 },
            "gate_held": [task(1).to_string()],
            "split_refusals": { task(1).to_string(): 1 },
            "asleep_wakes": { team_id(1).to_string(): 1 },
            "merges": { team_id(1).to_string(): { "82": { "head_moved": 2, "refused": true } } }
        })
    );
}

#[test]
fn an_unknown_key_in_escalations_is_refused() {
    for escalations in [
        json!({"unknown": 1}),
        json!({"merges": {team_id(1).to_string(): {"82": {"unknown": true}}}}),
    ] {
        let value = json!({"schema_version": 15, "teams": [], "escalations": escalations});
        let error = State::from_json(&value.to_string()).expect_err("unknown escalation key");

        assert!(matches!(error, StateError::Malformed { .. }));
    }
}

#[test]
fn a_cleared_merge_entry_is_not_written() {
    let mut state = two_teams();
    assert_eq!(state.escalations_mut().count_head_moved(team_id(1), pull()), 1);

    state.escalations_mut().clear_head_moved(&team_id(1), pull());

    let value: Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();
    assert_eq!(value.get("escalations"), None);
    assert!(state.escalations().is_empty());
}

#[test]
fn removing_a_team_drops_its_escalations() {
    let mut state = two_teams();
    populate(&mut state, 1, 1);
    populate(&mut state, 2, 4);
    // Include every crew task, not just the lead, in pruning.
    for member in [2, 3] {
        state.escalations_mut().count_send_back(task(member));
        state.escalations_mut().hold_for_human(task(member));
        state.escalations_mut().count_split_refusal(task(member));
    }
    let mut expected = state.clone();
    assert!(state.remove_team(&team_id(1)).is_some());

    assert_populated(&state, 2, 4);
    assert_eq!(state.escalations().asleep_wakes(&team_id(1)), 0);
    assert_eq!(state.escalations().head_moved(&team_id(1), pull()), 0);
    assert!(!state.escalations().is_refused(&team_id(1), pull()));
    for member in [1, 2, 3] {
        assert_eq!(state.escalations().sent_back(&task(member)), 0);
        assert!(!state.escalations().is_held(&task(member)));
        assert_eq!(state.escalations().split_refusals(&task(member)), 0);
    }
    expected.remove_team(&team_id(1));
    assert_eq!(state, expected);
    let unchanged = state.clone();
    assert_eq!(state.remove_team(&team_id(1)), None);
    assert_eq!(state, unchanged);
}

#[test]
fn clearing_budgets_preserves_other_tasks_and_merge_causes() {
    let mut state = two_teams();
    populate(&mut state, 1, 1);
    populate(&mut state, 2, 4);
    let escalations = state.escalations_mut();

    escalations.clear_gate(&task(1));
    escalations.clear_split_refusals(&task(1));
    escalations.clear_asleep_wakes(&team_id(1));
    escalations.clear_head_moved(&team_id(1), pull());
    assert!(escalations.is_refused(&team_id(1), pull()));
    let value: Value = serde_json::from_str(&serde_json::to_string(&escalations).unwrap()).unwrap();
    assert_eq!(value["merges"][team_id(1).as_str()]["82"], json!({"refused": true}));
    escalations.clear_refused(&team_id(1), pull());

    assert_eq!(escalations.sent_back(&task(1)), 0);
    assert!(!escalations.is_held(&task(1)));
    assert_eq!(escalations.split_refusals(&task(1)), 0);
    assert_eq!(escalations.asleep_wakes(&team_id(1)), 0);
    assert_eq!(escalations.head_moved(&team_id(1), pull()), 0);
    assert!(!escalations.is_refused(&team_id(1), pull()));
    assert_populated(&state, 2, 4);

    state.escalations_mut().clear_refused(&team_id(2), pull());
    assert_eq!(state.escalations().head_moved(&team_id(2), pull()), 2);
    let value: Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();
    assert_eq!(
        value["escalations"]["merges"],
        json!({team_id(2).to_string(): {"82": {"head_moved": 2}}})
    );
}

#[test]
fn counters_saturate_instead_of_wrapping() {
    let value = json!({
        "schema_version": 15,
        "teams": [],
        "escalations": {
            "gate_sent_back": {task(1).to_string(): u32::MAX},
            "split_refusals": {task(1).to_string(): u32::MAX},
            "asleep_wakes": {team_id(1).to_string(): u32::MAX},
            "merges": {team_id(1).to_string(): {"82": {"head_moved": u32::MAX}}}
        }
    });
    let mut state = State::from_json(&value.to_string()).unwrap();
    let escalations = state.escalations_mut();

    assert_eq!(escalations.count_send_back(task(1)), u32::MAX);
    assert_eq!(escalations.count_split_refusal(task(1)), u32::MAX);
    assert_eq!(escalations.count_asleep_wake(team_id(1)), u32::MAX);
    assert_eq!(escalations.count_head_moved(team_id(1), pull()), u32::MAX);
}

#[test]
fn empty_merge_records_are_removed_on_read() {
    let value = json!({
        "schema_version": 15,
        "teams": [],
        "escalations": {"merges": {
            team_id(1).to_string(): {"82": {}, "83": {"head_moved": 0, "refused": false}},
            team_id(2).to_string(): {}
        }}
    });
    let state = State::from_json(&value.to_string()).unwrap();

    assert_eq!(serde_json::to_value(state.escalations()).unwrap(), json!({}));
    assert_eq!(state.to_json().unwrap(), State::new().to_json().unwrap());
}

#[test]
fn clearing_absent_entries_is_idempotent() {
    let mut state = State::new();
    for _ in 0..2 {
        let escalations = state.escalations_mut();
        escalations.clear_gate(&task(1));
        escalations.clear_split_refusals(&task(1));
        escalations.clear_asleep_wakes(&team_id(1));
        escalations.clear_head_moved(&team_id(1), pull());
        escalations.clear_refused(&team_id(1), pull());
    }
    assert_eq!(state, State::new());
}

#[test]
fn each_escalation_kind_is_written_when_it_is_the_only_one() {
    for escalation in [
        json!({"gate_sent_back": {task(1).to_string(): 1}}),
        json!({"gate_held": [task(1).to_string()]}),
        json!({"split_refusals": {task(1).to_string(): 1}}),
        json!({"asleep_wakes": {team_id(1).to_string(): 1}}),
        json!({"merges": {team_id(1).to_string(): {"82": {"refused": true}}}}),
        json!({"merges": {team_id(1).to_string(): {"82": {"head_moved": 1}}}}),
    ] {
        let before = json!({"schema_version": 15, "teams": [], "escalations": escalation});
        let state = State::from_json(&before.to_string()).unwrap();
        let after: Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();

        assert_eq!(after, before);
        assert!(!state.escalations().is_empty());
    }
}

#[test]
fn clearing_a_merge_leaves_other_pull_requests_in_the_same_team() {
    let mut state = two_teams();
    let other = PrNumber::new(nz(83));
    let escalations = state.escalations_mut();
    assert_eq!(escalations.count_head_moved(team_id(1), pull()), 1);
    assert_eq!(escalations.count_head_moved(team_id(1), other), 1);
    escalations.refuse_merge(team_id(1), other);
    escalations.refuse_merge(team_id(1), other);

    escalations.clear_head_moved(&team_id(1), pull());

    assert_eq!(escalations.head_moved(&team_id(1), pull()), 0);
    assert_eq!(escalations.head_moved(&team_id(1), other), 1);
    assert!(escalations.is_refused(&team_id(1), other));
}

#[test]
fn invalid_pull_request_keys_and_counters_are_refused() {
    for escalation in [
        json!({"merges": {team_id(1).to_string(): {"0": {"refused": true}}}}),
        json!({"merges": {team_id(1).to_string(): {"invalid": {"refused": true}}}}),
        json!({"gate_sent_back": {task(1).to_string(): -1}}),
        json!({"split_refusals": {task(1).to_string(): 4_294_967_296_u64}}),
    ] {
        let value = json!({"schema_version": 15, "teams": [], "escalations": escalation});
        let error = State::from_json(&value.to_string()).expect_err("invalid escalation value");

        assert!(matches!(error, StateError::Malformed { .. }));
    }
}

#[test]
fn the_stuck_wakes_survive_a_round_trip_and_go_with_their_team() {
    let mut state = two_teams();
    let escalations = state.escalations_mut();
    assert_eq!(escalations.count_stuck_wake(task(2)), 1);
    assert_eq!(escalations.count_stuck_wake(task(2)), 2);
    assert_eq!(escalations.count_stuck_wake(task(5)), 1);
    assert!(!state.escalations().is_empty());
    assert_eq!(state.escalations().stuck_wakes(&task(3)), 0);

    let value: Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();
    assert_eq!(
        value["escalations"],
        json!({ "stuck_wakes": { task(2).to_string(): 2, task(5).to_string(): 1 } })
    );
    let back = State::from_json(&state.to_json().unwrap()).unwrap();
    assert_eq!(back, state);
    assert_eq!(back.escalations().stuck_wakes(&task(2)), 2);
    assert_eq!(back.escalations().stuck_wakes(&task(5)), 1);

    assert!(state.remove_team(&team_id(1)).is_some());
    assert_eq!(state.escalations().stuck_wakes(&task(2)), 0);
    assert_eq!(state.escalations().stuck_wakes(&task(5)), 1);

    state.escalations_mut().clear_stuck_wakes(&task(5));
    assert!(state.escalations().is_empty());
    let value: Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();
    assert_eq!(value.get("escalations"), None);
}
