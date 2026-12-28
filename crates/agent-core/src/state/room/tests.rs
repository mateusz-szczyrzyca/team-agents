//! Room state compatibility, retention, typed authors and bounded entry values.
use super::*;

fn entry(n: u64) -> RoomEntry {
    RoomEntry {
        id: format!("M-{n}").parse().unwrap(),
        at: "2026-12-28T12:00:00Z".parse().unwrap(),
        from: RoomAuthor::Human { login: None },
        kind: RoomKind::Message,
        text: "Zażółć **hello**".to_owned().try_into().unwrap(),
        to: None,
        reply_to: None,
    }
}
#[test]
fn a_state_without_a_room_loads_and_saves_byte_for_byte() {
    let before = include_str!("../../../tests/fixtures/state-before-room.json");
    let state = State::from_json(before).unwrap();
    assert_eq!(state.room(), &[]);
    assert_eq!(state.to_json().unwrap(), before);
}
#[test]
fn a_state_without_an_open_turn_loads_and_saves_byte_for_byte() {
    let before = include_str!("../../../tests/fixtures/state-before-open-turn.json");
    let state = State::from_json(before).unwrap();
    assert!(state.open_turn().is_none());
    assert_eq!(state.to_json().unwrap(), before);
}
#[test]
fn an_open_turn_is_kept_and_round_trips() {
    let mut state = State::new();
    state.record_room(entry(1), NonZeroUsize::new(10).unwrap());
    state.set_open_turn(Some(entry(2)));
    assert_eq!(state.open_turn(), Some(&entry(2)));
    let json = state.to_json().unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        value["supervision"]["open_turn"],
        serde_json::to_value(entry(2)).unwrap()
    );
    assert_eq!(State::from_json(&json).unwrap(), state);
}
#[test]
fn closing_the_turn_drops_its_open_entry_from_the_state() {
    let mut state = State::new();
    state.set_open_turn(Some(entry(2)));
    state.set_open_turn(None);
    let json = state.to_json().unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["supervision"], serde_json::json!({}));
    assert_eq!(state.open_turn(), None);
    let state = State::from_json(&json).unwrap();
    assert_eq!(state.open_turn(), None);
}
#[test]
fn the_room_retains_only_its_last_entries_and_round_trips() {
    let mut state = State::new();
    for n in 1..=23 {
        state.record_room(entry(n), NonZeroUsize::new(20).unwrap());
    }
    let expected: Vec<_> = (4..=23).map(entry).collect();
    assert_eq!(state.room(), expected);
    let json = state.to_json().unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["supervision"]["room"], serde_json::to_value(expected).unwrap());
    assert_eq!(State::from_json(&json).unwrap(), state);
}
#[test]
fn room_ids_and_text_are_bounded_on_input_and_deserialization() {
    for value in ["", "M-0", "M--1", "M-01", "M-18446744073709551616", "M-１", "x-1"] {
        assert_eq!(value.parse::<RoomId>(), Err(InvalidRoomId), "{value}");
        assert_eq!(
            serde_json::from_value::<RoomId>(serde_json::json!(value))
                .unwrap_err()
                .classify(),
            serde_json::error::Category::Data
        );
    }
    for value in ["M-1", "M-18446744073709551615"] {
        let id: RoomId = value.parse().unwrap();
        assert_eq!(id.to_string(), value);
        assert_eq!(serde_json::from_value::<RoomId>(serde_json::json!(value)).unwrap(), id);
    }
    for text in [String::new(), "é".repeat(8192)] {
        let value: RoomText = text.clone().try_into().unwrap();
        assert_eq!(value.as_str(), text);
        assert_eq!(
            serde_json::from_str::<RoomText>(&serde_json::to_string(&value).unwrap()).unwrap(),
            value
        );
    }
    let too_long = "é".repeat(8192) + "x";
    assert_eq!(RoomText::try_from(too_long.clone()), Err(InvalidRoomText));
    assert_eq!(
        serde_json::from_value::<RoomText>(serde_json::json!(too_long))
            .unwrap_err()
            .classify(),
        serde_json::error::Category::Data
    );
}
#[test]
fn authors_and_kinds_preserve_code_assigned_identity() {
    for (wire, author) in [
        ("human", RoomAuthor::Human { login: None }),
        (
            "human:owner@example.com",
            RoomAuthor::Human {
                login: Some("owner@example.com".parse().unwrap()),
            },
        ),
        ("supervisor:alpha", RoomAuthor::Supervisor("alpha".parse().unwrap())),
        ("daemon", RoomAuthor::Daemon),
    ] {
        assert_eq!(serde_json::to_value(&author).unwrap(), serde_json::json!(wire));
        assert_eq!(
            serde_json::from_value::<RoomAuthor>(serde_json::json!(wire)).unwrap(),
            author
        );
    }
    assert!(matches!(
        RoomAuthor::try_from("unknown".to_owned()),
        Err(InvalidRoomAuthor::Unknown)
    ));
    assert!(matches!(
        RoomAuthor::try_from("supervisor:UPPER".to_owned()),
        Err(InvalidRoomAuthor::Supervisor(_))
    ));
    assert!(matches!(
        RoomAuthor::try_from("human:bad".to_owned()),
        Err(InvalidRoomAuthor::Login(_))
    ));
    for kind in [RoomKind::Message, RoomKind::Action, RoomKind::Turn] {
        let mut row = entry(1);
        row.kind = kind;
        row.reply_to = Some("M-1".parse().unwrap());
        assert_eq!(
            serde_json::from_value::<RoomEntry>(serde_json::to_value(&row).unwrap()).unwrap(),
            row
        );
    }
}
