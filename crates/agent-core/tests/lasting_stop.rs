//! The stops of the human that the notice record cannot carry survive state round trips and are optional in old state.

use agent_core::ids::TaskId;
use agent_core::state::State;
use serde_json::json;

#[test]
fn lasting_stops_survive_a_state_round_trip() {
    let value = json!({
        "schema_version": agent_core::state::SCHEMA_VERSION,
        "teams": [],
        "lasting_stops": ["task-20261111-153001-k3x9", "task-20261111-153002-k3x9"]
    });

    let state = State::from_json(&value.to_string()).expect("the lasting stops load");

    assert!(state.lasting_stop(&"task-20261111-153001-k3x9".parse::<TaskId>().unwrap()));
    assert!(state.lasting_stop(&"task-20261111-153002-k3x9".parse::<TaskId>().unwrap()));
    assert!(!state.lasting_stop(&"task-20261111-153003-k3x9".parse::<TaskId>().unwrap()));
    let stored: serde_json::Value = serde_json::from_str(&state.to_json().expect("the state encodes")).expect("json");
    assert_eq!(stored, value);
}

#[test]
fn state_written_before_lasting_stops_loads_and_does_not_write_the_key() {
    let old = include_str!("fixtures/state-before-wake-delivery.json");

    let state = State::from_json(old).expect("an old state loads");

    assert!(!state.lasting_stop(&"task-20261111-153001-k3x9".parse::<TaskId>().unwrap()));
    let stored: serde_json::Value = serde_json::from_str(&state.to_json().expect("the state encodes")).expect("json");
    assert_eq!(stored.get("lasting_stops"), None);
}

#[test]
fn recording_and_clearing_a_lasting_stop_is_scoped_to_its_task() {
    let first = "task-20261111-153001-k3x9".parse::<TaskId>().unwrap();
    let second = "task-20261111-153002-k3x9".parse::<TaskId>().unwrap();
    let mut state = State::new();

    state.record_lasting_stop(first.clone(), true);
    state.record_lasting_stop(second.clone(), true);
    state.record_lasting_stop(first.clone(), false);

    assert!(!state.lasting_stop(&first));
    assert!(state.lasting_stop(&second));
}
