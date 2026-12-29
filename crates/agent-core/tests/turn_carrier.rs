//! A persisted carrying credential follows one running part and stays out of debug output.
use agent_core::{decide::turn::Phase, protocol::ControlToken, state::State};

fn legacy() -> Result<State, agent_core::state::StateError> {
    State::from_json(include_str!("fixtures/state-before-turn-credential.json"))
}

#[test]
fn a_running_credential_survives_reload_and_is_cleared_on_advance() {
    let mut state = legacy().unwrap();
    let credential = ControlToken::new("invented-carrier-secret".into());
    let running = state.room_turn().unwrap().clone().with_credential(credential.clone());
    assert_eq!(running.credential(), Some(&credential));
    state.set_room_turn(Some(running));
    let reloaded = State::from_json(&state.to_json().unwrap()).unwrap();
    let turn = reloaded.room_turn().unwrap();
    assert_eq!(turn.credential(), Some(&credential));
    let repeated = turn
        .clone()
        .started("2026-12-28T12:02:00Z".parse().unwrap())
        .with_credential(ControlToken::new("replacement-must-not-win".into()));
    assert_eq!(repeated, *turn);
    let next = repeated.advance().unwrap();
    assert_eq!(next.credential(), None);
    assert_eq!(next.phase(), Phase::Queued);
    assert_eq!(next.clone().with_credential(credential), next);
}

#[test]
fn a_legacy_running_turn_loads_and_saves_byte_for_byte() {
    let before = include_str!("fixtures/state-before-turn-credential.json");
    let state = legacy().unwrap();
    assert_eq!(state.room_turn().unwrap().credential(), None);
    assert_eq!(state.to_json().unwrap(), before);
}

#[test]
fn the_debug_of_a_turn_hides_its_credential() {
    let credential = ControlToken::new("invented-debug-carrier-secret".into());
    let turn = legacy()
        .unwrap()
        .room_turn()
        .unwrap()
        .clone()
        .with_credential(credential.clone());
    assert_eq!(turn.credential(), Some(&credential));
    assert!(!format!("{turn:?}").contains(credential.expose()));
}

#[test]
fn a_queued_turn_cannot_deserialize_carrying_authority() {
    let mut value = serde_json::to_value(legacy().unwrap()).unwrap();
    value["supervision"]["turn"]["phase"] = serde_json::json!({"status": "queued"});
    value["supervision"]["turn"]["credential"] = serde_json::json!("invented-queued-authority");
    assert!(matches!(
        State::from_json(&value.to_string()),
        Err(agent_core::state::StateError::Malformed { source }) if source.is_data()
    ));
}
