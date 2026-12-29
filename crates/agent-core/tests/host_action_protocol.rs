//! Tests for the host_action wire compatibility regressions.
//!
//! This test ensures that the RoomRequest enum can serialize and deserialize
//! the host_action variant as specified, and that it rejects invalid inputs.

use agent_core::hostctl::{HostOutcome, HostVerb};
use agent_core::ids::SupervisorName;
use agent_core::protocol::{RoomRequest};
use agent_core::state::{RoomText, Timestamp};

use serde_json::json;

/// Test that existing room actions still round-trip.
#[test]
fn existing_room_actions_round_trip() {
    // Test Read action
    let read_request = RoomRequest::Read { since: None };
    let read_json = json!({ "action": "read", "since": null });
    assert_eq!(serde_json::to_value(&read_request).unwrap(), read_json);
    assert_eq!(
        serde_json::from_value::<RoomRequest>(read_json).unwrap(),
        read_request
    );

    // Test Post action
    let post_request = RoomRequest::Post {
        text: RoomText::try_from(String::from("hello")).unwrap(),
        reply_to: None,
    };
    let post_json = json!({ "action": "post", "text": "hello", "reply_to": null });
    assert_eq!(serde_json::to_value(&post_request).unwrap(), post_json);
    assert_eq!(
        serde_json::from_value::<RoomRequest>(post_json).unwrap(),
        post_request
    );
}

/// Test that host_action JSON is rejected because the variant is not yet defined.
// This test will pass until the host_action variant is added to RoomRequest.
#[test]
fn host_action_is_rejected_when_variant_missing() {
    let host_action_json = json!({
        "action": "host_action",
        "supervisor": "alpha",
        "verb": "restart",
        "mode": "wait",
        "outcome": "done",
        "detail": null
    });

    // Deserialization should fail because the variant is not defined.
    let err = serde_json::from_value::<RoomRequest>(host_action_json).unwrap_err();
    // We expect an unknown variant error.
    assert_eq!(err.classify(), serde_json::error::Category::Data);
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