//! Optional turn state preserves pre-turn room state and carries queued/running progress.
use agent_core::config::Config;
use agent_core::decide::turn::{Phase, Turn};
use agent_core::state::{State, Timestamp};

#[test]
fn a_state_without_a_turn_loads_and_saves_byte_for_byte() {
    let before = include_str!("fixtures/state-before-turn.json");
    let mut state = State::from_json(before).unwrap();
    assert_eq!(state.room_turn(), None);
    assert_eq!(state.room().len(), 1);
    state.set_room_turn(None);
    assert_eq!(state.to_json().unwrap(), before);
    let mut empty = State::new();
    let original = empty.to_json().unwrap();
    empty.set_room_turn(None);
    assert_eq!(empty.to_json().unwrap(), original);
}

#[test]
fn queued_and_running_turns_round_trip_and_clear_without_changing_room_entries() {
    let before = include_str!("fixtures/state-before-turn.json");
    let config = Config::from_toml_str(
        "[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n[supervisors.zeta]\ncli = 'codex'\n[supervisors.alpha]\ncli = 'claude'\n",
    ).unwrap();
    let mut turn = Turn::open(&config, "M-1".parse().unwrap(), None).unwrap();
    turn.join("M-2".parse().unwrap());
    let started: Timestamp = "2026-12-28T12:01:00Z".parse().unwrap();
    for (part, phase) in [
        (turn.clone(), Phase::Queued),
        (turn.started(started), Phase::Running { started }),
    ] {
        let mut state = State::from_json(before).unwrap();
        let entries = state.room().to_vec();
        state.set_room_turn(Some(part.clone()));
        assert_eq!(state.room_turn(), Some(&part));
        let encoded = state.to_json().unwrap();
        let mut loaded = State::from_json(&encoded).unwrap();
        assert_eq!(loaded, state);
        assert_eq!(loaded.room_turn().map(Turn::phase), Some(phase));
        let next = loaded.room_turn().unwrap().clone().advance().unwrap();
        assert_eq!(next.current().as_str(), "alpha");
        assert_eq!(next.phase(), Phase::Queued);
        assert_eq!(loaded.room(), entries);
        loaded.set_room_turn(None);
        assert_eq!(loaded.to_json().unwrap(), before);
    }
}

#[test]
fn a_turn_can_be_saved_before_room_retention_is_initialized() {
    let config = Config::from_toml_str(
        "[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n[supervisors.only]\ncli = 'codex'\n",
    )
    .unwrap();
    let part = Turn::open(&config, "M-1".parse().unwrap(), None).unwrap();
    let mut state = State::new();
    state.set_room_turn(Some(part.clone()));
    assert_eq!(state.room_turn(), Some(&part));
    let saved = state.to_json().unwrap();
    assert_eq!(State::from_json(&saved).unwrap(), state);
    assert_eq!(state.room(), &[]);
}
