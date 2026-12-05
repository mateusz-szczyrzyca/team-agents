//! State written before base-gate fixes remains readable without a synthetic gate cause.

use agent_core::state::State;

#[test]
fn old_state_defaults_base_gate_fix_passes_to_empty() {
    let state = State::from_json(include_str!("fixtures/state-before-base-gate-fixes.json")).unwrap();
    let items = state
        .teams()
        .iter()
        .flat_map(agent_core::state::Team::items)
        .collect::<Vec<_>>();
    assert_eq!(items.len(), 4);
    for item in items {
        assert_eq!(item.base_gate_fix_passes(), &[]);
        assert_eq!(item.review_requested_fix_passes(), item.fix_passes().len());
    }
    let saved = state.to_json().unwrap();
    let wire: serde_json::Value = serde_json::from_str(&saved).unwrap();
    for team in wire["teams"].as_array().unwrap() {
        for item in team["items"].as_array().unwrap() {
            assert_eq!(item.get("base_gate_fix_passes"), None);
        }
    }
    assert_eq!(State::from_json(&saved).unwrap(), state);
}
