//! Optional control credentials and run identities preserve the existing request wire format.

use agent_core::protocol::{Client, Command, ControlToken, ProtocolError, Request, RequestId, StatusRequest};
use serde_json::{Value, json};

/// A credential distinct from the redaction marker.
const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A valid task identity shared by the wire cases.
const TASK: &str = "task-20261211-002632-a1b2";

/// Literal request lines from the pre-token baseline.
const LEGACY: &str = include_str!("fixtures/control-token-legacy-requests.jsonl");

/// The three public client shapes, with a non-ASCII dashboard identity.
fn clients() -> [Value; 3] {
    [
        json!({"kind": "cli"}),
        json!({"kind": "dashboard", "login": "żaneta@example.com"}),
        json!({"kind": "run", "task": TASK}),
    ]
}

/// A request body independent of credential and client shape.
fn wire(client: Value) -> Value {
    json!({"protocol": 3, "id": 7, "client": client, "request": {"command": "status"}})
}

#[test]
fn every_client_round_trips_with_and_without_a_token() {
    for client in clients() {
        for token in [None, Some(TOKEN)] {
            let mut original = wire(client.clone());
            if let Some(token) = token {
                original["token"] = json!(token);
            }
            let request = Request::from_line(&original.to_string()).expect("supported request shape");
            let encoded: Value = serde_json::from_str(&request.to_line().unwrap()).unwrap();
            assert_eq!(encoded, original);
            assert_eq!(Request::from_line(&encoded.to_string()).unwrap(), request);
            assert_eq!(serde_json::to_value(&request.client).unwrap(), client);
        }
    }
}

#[test]
fn every_supported_protocol_reads_optional_tokens_and_run_clients() {
    for version in [3, 4, 5, 6, 7, 8, 10, 11, 12, 13] {
        let mut original = wire(json!({"kind": "run", "task": TASK}));
        original["protocol"] = json!(version);
        original["token"] = json!(TOKEN);
        let (request, format) = Request::from_line_negotiated(&original.to_string()).expect("supported version");
        let encoded: Value = serde_json::from_str(&request.to_line_for(format).unwrap()).unwrap();
        assert_eq!(encoded, original);
    }
}

#[test]
fn baseline_cli_and_dashboard_lines_read_and_write_unchanged() {
    for line in LEGACY.lines() {
        let request = Request::from_line(line).unwrap();
        assert_eq!(request.to_line().unwrap(), format!("{line}\n"));
    }
    let request = Request::new(
        RequestId(7),
        Client::Cli,
        Command::Status(StatusRequest { target: None }),
    );
    assert_eq!(serde_json::to_value(request).unwrap(), wire(json!({"kind": "cli"})));
}

#[test]
fn credentials_are_redacted_from_debug_and_display_but_survive_transport() {
    let token = ControlToken::new(TOKEN.to_owned());
    assert_eq!(format!("{token:?}"), "ControlToken(<redacted>)");
    assert_eq!(token.to_string(), "<redacted>");
    assert_eq!(token.expose(), TOKEN);
    assert_eq!(serde_json::to_value(&token).unwrap(), json!(TOKEN));
    assert_eq!(serde_json::from_value::<ControlToken>(json!(TOKEN)).unwrap(), token);
    for client in clients() {
        let mut original = wire(client);
        original["token"] = json!(TOKEN);
        let request = Request::from_line(&original.to_string()).unwrap();
        assert!(!format!("{request:?}").contains(TOKEN));
        assert!(!format!("{request:#?}").contains(TOKEN));
        assert!(!serde_json::to_string(&request.client).unwrap().contains(TOKEN));
    }
}

#[test]
fn unknown_fields_and_misplaced_credentials_are_still_refused() {
    let invalid_clients = [
        json!({"kind": "cli", "extra": 1}),
        json!({"kind": "dashboard", "login": "you@example.com", "extra": 1}),
        json!({"kind": "run", "task": TASK, "extra": 1}),
        json!({"kind": "cli", "token": TOKEN}),
        json!({"kind": "dashboard", "login": "you@example.com", "token": TOKEN}),
        json!({"kind": "run", "task": TASK, "token": TOKEN}),
        json!({"kind": "run"}),
        json!({"kind": "run", "task": "invalid"}),
        json!({"kind": "run", "task": TASK, "login": "you@example.com"}),
    ];
    for client in invalid_clients {
        assert!(matches!(
            Request::from_line(&wire(client).to_string()),
            Err(ProtocolError::Malformed { .. })
        ));
    }
    let mut extra = wire(json!({"kind": "cli"}));
    extra["extra"] = json!(1);
    assert!(matches!(
        Request::from_line(&extra.to_string()),
        Err(ProtocolError::Malformed { .. })
    ));
}
