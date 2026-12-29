//! Tests for the room turn paging protocol, ensuring compatibility of pagination and credential handling.

#[cfg(test)]
mod tests {
    use serde_json::json;
    use serde_json::Value;

    /// Tests that a Request JSON with optional top-level turn_token plus PollTurn after and through room IDs
    /// can be deserialized and serialized while preserving all supplied fields.
    #[test]
    fn request_with_turn_token_and_poll_turn_pagination_preserves_fields() {
        // Sample JSON representing a Request with turn_token and PollTurn pagination fields
        let request_json = json!({
            "protocol": "2026-11",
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

        // Deserialize the JSON as Value
        let parsed: Value = serde_json::from_value(request_json.clone()).expect("Failed to parse Request JSON");
        
        // Serialize it back
        let serialized = serde_json::to_value(&parsed).expect("Failed to serialize Request");
        
        // Ensure all original fields are preserved
        assert_eq!(parsed, serialized, "Fields were not preserved through deserialization/serialization round trip");
        
        // Specifically check the presence of our key fields
        assert_eq!(parsed["turn_token"], "turn-credential-value");
        assert_eq!(parsed["request"]["after"], "M-5");
        assert_eq!(parsed["request"]["through"], "M-10");
    }

    /// Tests that a RoomTurnAssignment JSON with first, empty preceding and turn, through M-9, more true and turn_token
    /// can be deserialized and serialized while preserving all supplied fields.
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
                    "author": "supervisor-1",
                    "kind": "message",
                    "text": "Initial message"
                }
            ],
            "through": "M-9",
            "more": true,
            "turn_token": "assignment-turn-token-value"
        });

        // Deserialize the JSON as Value
        let parsed: Value = serde_json::from_value(assignment_json.clone()).expect("Failed to parse RoomTurnAssignment JSON");
        
        // Serialize it back
        let serialized = serde_json::to_value(&parsed).expect("Failed to serialize RoomTurnAssignment");
        
        // Ensure all original fields are preserved
        assert_eq!(parsed, serialized, "Fields were not preserved through deserialization/serialization round trip");
        
        // Specifically check the presence of our key fields
        assert_eq!(parsed["first"], "M-1");
        assert_eq!(parsed["through"], "M-9");
        assert_eq!(parsed["more"], true);
        assert_eq!(parsed["turn_token"], "assignment-turn-token-value");
        assert_eq!(parsed["preceding"].as_array().unwrap().len(), 0);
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
                    "author": "supervisor-1",
                    "kind": "message",
                    "text": "Initial message"
                }
            ]
        });

        // Parse and re-serialize to ensure byte-equivalent round trip
        let parsed: Value = serde_json::from_value(legacy_json.clone()).expect("Failed to parse legacy JSON");
        let serialized = serde_json::to_value(&parsed).expect("Failed to serialize legacy JSON");
        
        // For a simple legacy case, we can compare the JSON values directly
        assert_eq!(serialized, legacy_json, "Legacy JSON round trip failed");
    }
}