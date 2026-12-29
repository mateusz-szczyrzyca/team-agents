//! Tests for the room turn paging protocol, ensuring compatibility of pagination and credential handling.

#[cfg(test)]
mod tests {
    use agent_core::protocol::{
        Command, ControlToken, PROTOCOL_VERSION, Request, RequestId, RoomRequest, RoomTurnAssignment,
    };
    use agent_core::state::RoomId;
    use serde_json::json;

    /// The room identifier of the wire, `M-<n>`.
    fn room_id(text: &str) -> RoomId {
        text.parse().expect("a room identifier")
    }

    /// Tests that a `Request` JSON with optional top-level `turn_token` plus `PollTurn` `after` and `through` room
    /// IDs can be deserialized and serialized while preserving all supplied fields.
    #[test]
    fn request_with_turn_token_and_poll_turn_pagination_preserves_fields() {
        // Sample JSON representing a Request with turn_token and PollTurn pagination fields
        let request_json = json!({
            "protocol": PROTOCOL_VERSION,
            "id": 12345,
            "client": {
                "kind": "run",
                "task": "task-20261111-153002-k3x9"
            },
            "token": "control-token-value",
            "turn_token": "turn-credential-value",
            "request": {
                "command": "room",
                "action": "poll_turn",
                "include_context": true,
                "after": "M-5",
                "through": "M-10"
            }
        });

        // Deserialize the JSON as the protocol type
        let parsed: Request = serde_json::from_value(request_json.clone()).expect("Failed to parse Request JSON");

        // Serialize it back
        let serialized = serde_json::to_value(&parsed).expect("Failed to serialize Request");

        // Ensure all original fields are preserved
        assert_eq!(
            serialized, request_json,
            "Fields were not preserved through deserialization/serialization round trip"
        );

        // Specifically check the presence of our key fields
        assert_eq!(serialized["turn_token"], "turn-credential-value");
        assert_eq!(serialized["request"]["after"], "M-5");
        assert_eq!(serialized["request"]["through"], "M-10");

        // The decoded request carries the same number, the same credentials and the same cursors
        assert_eq!(parsed.id, RequestId(12345));
        assert_eq!(
            parsed.token.as_ref().map(ControlToken::expose),
            Some("control-token-value")
        );
        assert_eq!(
            parsed.turn_token.as_ref().map(ControlToken::expose),
            Some("turn-credential-value")
        );
        let Command::Room(RoomRequest::PollTurn {
            include_context,
            after,
            through,
        }) = parsed.command
        else {
            panic!("the decoded command is a room poll");
        };
        assert!(include_context);
        assert_eq!(after, Some(room_id("M-5")));
        assert_eq!(through, Some(room_id("M-10")));
    }

    /// Tests that a `RoomTurnAssignment` JSON with `first`, empty `preceding` and `turn`, `through` `M-9`, `more`
    /// true and `turn_token` can be deserialized and serialized while preserving all supplied fields.
    #[test]
    fn room_turn_assignment_preserves_all_fields() {
        // Sample JSON representing a RoomTurnAssignment with all relevant fields
        let assignment_json = json!({
            "first": "M-1",
            "preceding": [],
            "turn": [
                {
                    "id": "M-1",
                    "at": "2026-12-01T10:00:00Z",
                    "from": "supervisor:alpha",
                    "kind": "message",
                    "text": "Initial message"
                }
            ],
            "through": "M-9",
            "more": true,
            "turn_token": "assignment-turn-token-value"
        });

        // Deserialize the JSON as the protocol type
        let parsed: RoomTurnAssignment =
            serde_json::from_value(assignment_json.clone()).expect("Failed to parse RoomTurnAssignment JSON");

        // Serialize it back
        let serialized = serde_json::to_value(&parsed).expect("Failed to serialize RoomTurnAssignment");

        // Ensure all original fields are preserved
        assert_eq!(
            serialized, assignment_json,
            "Fields were not preserved through deserialization/serialization round trip"
        );

        // Specifically check the presence of our key fields
        assert_eq!(serialized["first"], "M-1");
        assert_eq!(serialized["through"], "M-9");
        assert_eq!(serialized["more"], true);
        assert_eq!(serialized["turn_token"], "assignment-turn-token-value");
        assert_eq!(serialized["preceding"].as_array().unwrap().len(), 0);

        // The decoded assignment carries the same boundary, flag, credential and entries
        assert_eq!(parsed.first, room_id("M-1"));
        assert_eq!(parsed.through, Some(room_id("M-9")));
        assert!(parsed.more);
        assert_eq!(parsed.preceding.len(), 0);
        assert_eq!(parsed.turn.len(), 1);
        assert_eq!(
            parsed.turn_token.as_ref().map(ControlToken::expose),
            Some("assignment-turn-token-value")
        );
    }

    /// Legacy test ensuring byte-equivalent JSON values for backwards compatibility.
    #[test]
    fn legacy_no_new_fields_round_trip() {
        // Sample legacy JSON without any new fields
        let legacy_json = json!({
            "first": "M-1",
            "preceding": [],
            "turn": [
                {
                    "id": "M-1",
                    "at": "2026-12-01T10:00:00Z",
                    "from": "supervisor:alpha",
                    "kind": "message",
                    "text": "Initial message"
                }
            ]
        });

        // Parse and re-serialize to ensure byte-equivalent round trip
        let parsed: RoomTurnAssignment =
            serde_json::from_value(legacy_json.clone()).expect("Failed to parse legacy JSON");
        let serialized = serde_json::to_value(&parsed).expect("Failed to serialize legacy JSON");

        // For a simple legacy case, we can compare the JSON values directly
        assert_eq!(serialized, legacy_json, "Legacy JSON round trip failed");

        // The legacy wire form names no new field at all
        assert_eq!(parsed.through, None);
        assert!(!parsed.more);
        assert_eq!(parsed.turn_token, None);
    }
}
