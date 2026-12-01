//! The cursor of the messages the bus holds for the human: what the state writes, what it reads and what a state written
//! before the cursor loads as.

use serde_json::json;

use super::{SCHEMA_VERSION, State};

#[test]
fn a_new_state_has_no_human_messages_cursor() {
    assert_eq!(State::new().human_messages_cursor(), None);
}

#[test]
fn the_human_messages_cursor_is_written_and_read_again() {
    let mut state = State::new();
    state.set_human_messages_cursor(412);

    let text = state.to_json().unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();

    assert_eq!(value["human_messages_cursor"], json!(412));
    assert_eq!(State::from_json(&text).unwrap().human_messages_cursor(), Some(412));
}

#[test]
fn a_state_without_a_cursor_is_written_without_the_key() {
    let text = State::new().to_json().unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();

    assert_eq!(value.get("human_messages_cursor"), None);
}

#[test]
fn a_state_written_before_the_cursor_loads_without_one() {
    // The form of a state before the cursor: the schema version and the teams, nothing else.
    let text = format!(r#"{{"schema_version":{SCHEMA_VERSION},"teams":[]}}"#);

    let state = State::from_json(&text).unwrap();

    assert_eq!(state.human_messages_cursor(), None);
}
