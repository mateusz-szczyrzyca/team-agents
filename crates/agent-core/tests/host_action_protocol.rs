//! Tests for the `host_action` wire compatibility regressions.
//!
//! This test ensures that the `RoomRequest` enum can serialize and deserialize
//! the `host_action` variant as specified, and that it rejects invalid inputs.

use agent_core::protocol::RoomRequest;
use agent_core::state::RoomText;

use serde_json::json;

/// Test that existing room actions still round-trip.
#[test]
fn existing_room_actions_round_trip() {
    // Test Read action
    let read_request = RoomRequest::Read { since: None };
    let read_json = json!({ "action": "read", "since": null });
    assert_eq!(serde_json::to_value(&read_request).unwrap(), read_json);
    assert_eq!(serde_json::from_value::<RoomRequest>(read_json).unwrap(), read_request);

    // Test Post action
    let post_request = RoomRequest::Post {
        text: RoomText::try_from(String::from("hello")).unwrap(),
        reply_to: None,
        request: None,
    };
    let post_json = json!({ "action": "post", "text": "hello", "reply_to": null });
    assert_eq!(serde_json::to_value(&post_request).unwrap(), post_json);
    assert_eq!(serde_json::from_value::<RoomRequest>(post_json).unwrap(), post_request);
}

/// Every valid structured host audit action round-trips exactly.
#[test]
fn host_action_round_trips_with_typed_results() {
    for (verb, mode, outcome) in [
        ("restart", Some("wait"), "done"),
        ("status", None, "done"),
        ("notify", None, "refused"),
        ("rebuild", None, "failed"),
    ] {
        let value = json!({"action":"host_action", "supervisor":"alpha", "verb":verb,
            "mode":mode, "outcome":outcome, "detail":null});
        let request = serde_json::from_value::<RoomRequest>(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), value);
    }
}

/// Test that unknown verb is rejected.
#[test]
fn unknown_verb_is_rejected() {
    let json = json!({
        "action": "host_action",
        "supervisor": "alpha",
        "verb": "unknown_verb",
        "mode": "wait",
        "outcome": "done",
        "detail": null
    });

    let err = serde_json::from_value::<RoomRequest>(json).unwrap_err();
    assert_eq!(err.classify(), serde_json::error::Category::Data);
}

/// Test that unknown outcome is rejected.
#[test]
fn unknown_outcome_is_rejected() {
    let json = json!({
        "action": "host_action",
        "supervisor": "alpha",
        "verb": "restart",
        "mode": "wait",
        "outcome": "unknown_outcome",
        "detail": null
    });

    let err = serde_json::from_value::<RoomRequest>(json).unwrap_err();
    assert_eq!(err.classify(), serde_json::error::Category::Data);
}

/// Test that invalid supervisor is rejected.
#[test]
fn invalid_supervisor_is_rejected() {
    // We assume that an empty string is not a valid supervisor name.
    let json = json!({
        "action": "host_action",
        "supervisor": "",
        "verb": "restart",
        "mode": "wait",
        "outcome": "done",
        "detail": null
    });

    let err = serde_json::from_value::<RoomRequest>(json).unwrap_err();
    assert_eq!(err.classify(), serde_json::error::Category::Data);
}

/// Test that overlong detail is rejected.
#[test]
fn overlong_detail_is_rejected() {
    let overlong_text = "x".repeat(16 * 1024 + 1); // 16 KiB + 1 byte
    let json = json!({
        "action": "host_action",
        "supervisor": "alpha",
        "verb": "restart",
        "mode": "wait",
        "outcome": "done",
        "detail": overlong_text
    });

    let err = serde_json::from_value::<RoomRequest>(json).unwrap_err();
    assert_eq!(err.classify(), serde_json::error::Category::Data);
}

/// Test that unknown extra fields are rejected.
#[test]
fn unknown_extra_fields_are_rejected() {
    let json = json!({
        "action": "host_action",
        "supervisor": "alpha",
        "verb": "restart",
        "mode": "wait",
        "outcome": "done",
        "detail": null,
        "extra_field": "should be rejected"
    });

    let err = serde_json::from_value::<RoomRequest>(json).unwrap_err();
    assert_eq!(err.classify(), serde_json::error::Category::Data);
}
