//! Persisted supervisor turns carry an optional carrier credential, and turns written before it stay unchanged.

use agent_core::decide::turn::{Phase, Turn};
use agent_core::ids::SupervisorName;
use agent_core::state::{RoomId, Timestamp};

/// A turn persisted before the carrier existed: the five known fields in serialization order, no credentials.
const LEGACY: &str = r#"{"first":"M-1","latest":"M-1","current":"zeta","remaining":["alpha"],"phase":{"status":"running","started":"2026-12-28T12:00:00Z"}}"#;

/// An invented control token carried by the running part; it must never reach the turn's `Debug`.
const TOKEN: &str = "4f8a2c6e9b1d375a0e4c8f2b6d9a1c5e7f3b0d8a2c6e9f14b7d3a5c8e0f2b6d9";

/// The legacy turn with the carrier credential appended after the known fields.
const CARRIED: &str = r#"{"first":"M-1","latest":"M-1","current":"zeta","remaining":["alpha"],"phase":{"status":"running","started":"2026-12-28T12:00:00Z"},"carrier":"4f8a2c6e9b1d375a0e4c8f2b6d9a1c5e7f3b0d8a2c6e9f14b7d3a5c8e0f2b6d9"}"#;

/// The turn after zeta's part closes: alpha is queued, nobody is left to answer, and no credential is carried.
const ADVANCED: &str = r#"{"first":"M-1","latest":"M-1","current":"alpha","remaining":[],"phase":{"status":"queued"}}"#;

#[test]
fn a_legacy_turn_without_a_carrier_field_round_trips_byte_for_byte() {
    let turn: Turn = serde_json::from_str(LEGACY).expect("the legacy turn is valid");

    assert_eq!(turn.first(), &"M-1".parse::<RoomId>().expect("a room id"));
    assert_eq!(turn.latest(), &"M-1".parse::<RoomId>().expect("a room id"));
    assert_eq!(
        turn.current(),
        &"zeta".parse::<SupervisorName>().expect("a supervisor name")
    );
    assert_eq!(
        turn.phase(),
        Phase::Running {
            started: "2026-12-28T12:00:00Z".parse::<Timestamp>().expect("a valid timestamp")
        }
    );
    assert_eq!(serde_json::to_string(&turn).expect("serialized"), LEGACY);
}

#[test]
fn a_turn_with_a_persisted_carrier_field_round_trips_byte_for_byte() {
    let turn: Turn = serde_json::from_str(CARRIED).expect("the carried turn is valid");

    assert_eq!(turn.first(), &"M-1".parse::<RoomId>().expect("a room id"));
    assert_eq!(turn.latest(), &"M-1".parse::<RoomId>().expect("a room id"));
    assert_eq!(
        turn.current(),
        &"zeta".parse::<SupervisorName>().expect("a supervisor name")
    );
    assert_eq!(
        turn.phase(),
        Phase::Running {
            started: "2026-12-28T12:00:00Z".parse::<Timestamp>().expect("a valid timestamp")
        }
    );
    assert_eq!(serde_json::to_string(&turn).expect("serialized"), CARRIED);
}

#[test]
fn the_debug_of_a_carried_turn_hides_the_carrier_token() {
    let turn: Turn = serde_json::from_str(CARRIED).expect("the carried turn is valid");

    let debug = format!("{turn:?}");
    assert!(!debug.contains(TOKEN), "Debug exposes the carrier: {debug}");
}

#[test]
fn advancing_a_carried_turn_writes_no_carrier_with_a_queued_part_for_alpha() {
    let turn: Turn = serde_json::from_str(CARRIED).expect("the carried turn is valid");

    let advanced = turn.advance().expect("alpha is still to answer");
    assert_eq!(
        advanced.current(),
        &"alpha".parse::<SupervisorName>().expect("a supervisor name")
    );
    assert_eq!(advanced.phase(), Phase::Queued);
    assert_eq!(serde_json::to_string(&advanced).expect("serialized"), ADVANCED);
}
