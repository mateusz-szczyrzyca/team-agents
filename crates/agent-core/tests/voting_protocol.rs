//! Voting commands remain available without changing-request permissions.
use agent_core::decide::control::supervisor_may;
use agent_core::protocol::Command;

#[test]
fn voting_commands_are_always_allowed_to_supervisors() {
    for value in [
        serde_json::json!({"command":"proposals"}),
        serde_json::json!({"command":"vote","proposal":"P-1","yes":true,"reason":"because"}),
    ] {
        let command: Command = serde_json::from_value(value.clone()).expect("voting command decodes");
        assert!(supervisor_may(&command, &[]));
        assert_eq!(serde_json::to_value(&command).expect("command encodes"), value);
        assert!(matches!(command.name(), "vote" | "proposals"));
    }
}

#[test]
fn vote_reasons_keep_the_room_text_bound() {
    let value = serde_json::json!({"command":"vote","proposal":"P-1","yes":true,"reason":"x".repeat(16_385)});
    serde_json::from_value::<Command>(value).expect_err("oversized vote reason is rejected");
}
