//! Optional room recipients preserve the state format written before directed messages.
use agent_core::state::{InvalidRoomRecipient, RoomAuthor, RoomRecipient, State};

#[test]
fn a_state_without_a_room_recipient_loads_and_saves_byte_for_byte() {
    let before = include_str!("fixtures/state-before-room-recipient.json");
    let state = State::from_json(before).unwrap();
    assert_eq!(state.room().len(), 1);
    assert_eq!(state.room()[0].to, None);
    assert_eq!(state.to_json().unwrap(), before);
}

#[test]
fn a_named_room_recipient_is_preserved_in_state() {
    let mut value: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/state-before-room-recipient.json")).unwrap();
    value["supervision"]["room"][0]["to"] = serde_json::json!("supervisor:alpha");
    let state = State::from_json(&value.to_string()).unwrap();
    let expected = RoomRecipient::from("alpha".parse::<agent_core::ids::SupervisorName>().unwrap());
    assert_eq!(state.room()[0].to.as_ref(), Some(&expected));
    assert_eq!(expected.supervisor().as_str(), "alpha");
    let encoded = state.to_json().unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&encoded).unwrap(), value);
    assert_eq!(State::from_json(&encoded).unwrap(), state);
}

#[test]
fn only_supervisors_can_be_recipients() {
    for author in [RoomAuthor::Daemon, RoomAuthor::Human { login: None }] {
        assert_eq!(RoomRecipient::try_from(author), Err(InvalidRoomRecipient));
    }
    for recipient in [
        "daemon",
        "human",
        "human:owner@example.com",
        "supervisor:UPPER",
        "unknown",
    ] {
        let error = serde_json::from_value::<RoomRecipient>(serde_json::json!(recipient)).unwrap_err();
        assert_eq!(error.classify(), serde_json::error::Category::Data);
    }
}
