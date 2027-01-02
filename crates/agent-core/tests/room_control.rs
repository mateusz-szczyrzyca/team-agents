//! Room wire operations are authenticated independently of team control permissions.
use agent_core::decide::control::{Authority, Listener, LiveRun, Refusal, TokenRequirement, authorize, supervisor_may};
use agent_core::protocol::{Client, Command, ControlToken, Frame, Reply, Request, RequestId, Response, RoomRequest};
use agent_core::state::InvalidRoomText;

fn operations() -> Result<Vec<RoomRequest>, InvalidRoomText> {
    Ok(vec![
        RoomRequest::Read { since: None },
        RoomRequest::Say {
            supervisor: None,
            text: "hello supervisors".to_owned().try_into()?,
            reply_to: None,
            request: None,
        },
        RoomRequest::Post {
            text: "進捗 **ready**".to_owned().try_into()?,
            reply_to: None,
            request: None,
        },
        RoomRequest::Pass {
            reason: "nothing to add".to_owned().try_into()?,
        },
    ])
}

#[test]
fn room_actions_and_pages_round_trip_with_an_explicit_action_tag() {
    for operation in operations().unwrap() {
        let request = Request::new(RequestId(1), Client::Cli, Command::Room(operation));
        let line = request.to_line().unwrap();
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["request"]["command"], "room");
        assert!(matches!(
            value["request"]["action"].as_str(),
            Some("read" | "say" | "post" | "pass")
        ));
        assert_eq!(Request::from_line(&line).unwrap(), request);
        assert_eq!(request.command.name(), "room");
    }
    let reply = Frame::Response(Response::ok(
        RequestId(1),
        Reply::Room {
            entries: vec![],
            more: false,
        },
    ));
    assert_eq!(Frame::from_line(&reply.to_line().unwrap()).unwrap(), reply);
}

#[test]
fn an_old_say_request_without_the_field_still_parses() {
    for (old, expected) in [
        (
            serde_json::json!({"command": "room", "action": "say", "text": "hello"}),
            RoomRequest::Say {
                supervisor: None,
                text: "hello".to_owned().try_into().unwrap(),
                reply_to: None,
                request: None,
            },
        ),
        (
            serde_json::json!({"command": "room", "action": "say", "supervisor": null, "text": "hello"}),
            RoomRequest::Say {
                supervisor: None,
                text: "hello".to_owned().try_into().unwrap(),
                reply_to: None,
                request: None,
            },
        ),
        (
            serde_json::json!({"command": "room", "action": "post", "text": "hello", "reply_to": null}),
            RoomRequest::Post {
                text: "hello".to_owned().try_into().unwrap(),
                reply_to: None,
                request: None,
            },
        ),
    ] {
        let request = Request::new(RequestId(1), Client::Cli, Command::Room(expected.clone()));
        let line = serde_json::json!({
            "protocol": 3, "id": 1, "client": {"kind": "cli"}, "request": old
        })
        .to_string();
        assert_eq!(Request::from_line(&line).unwrap(), request, "old {old}");
        let value: serde_json::Value = serde_json::from_str(&request.to_line().unwrap()).unwrap();
        assert!(value["request"].get("request").is_none(), "absent ids are not written");
    }
}

#[test]
fn an_old_carried_post_without_the_field_still_parses() {
    let old = serde_json::json!({
        "command": "room",
        "action": "carried_post",
        "text": "hello",
        "reply_to": null,
        "turn": "invented-turn"
    });
    let expected = RoomRequest::CarriedPost {
        text: "hello".to_owned().try_into().unwrap(),
        reply_to: None,
        turn: ControlToken::new("invented-turn".to_owned()),
        request: None,
    };
    let request = Request::new(RequestId(1), Client::Cli, Command::Room(expected));
    let line = serde_json::json!({
        "protocol": 3, "id": 1, "client": {"kind": "cli"}, "request": old
    })
    .to_string();
    assert_eq!(Request::from_line(&line).unwrap(), request, "old {old}");
    let value: serde_json::Value = serde_json::from_str(&request.to_line().unwrap()).unwrap();
    assert!(value["request"].get("request").is_none(), "absent ids are not written");
}

#[test]
fn an_old_applied_reply_without_the_entry_field_still_parses() {
    let reply = Frame::Response(Response::ok(
        RequestId(1),
        Reply::Applied {
            tasks: vec![],
            entry: None,
        },
    ));
    let old = serde_json::json!({"type": "response", "protocol": 3, "id": 1, "result": {"status": "ok", "reply": {"kind": "applied", "tasks": []}}}).to_string();
    assert_eq!(Frame::from_line(&old).unwrap(), reply);
    let value: serde_json::Value = serde_json::from_str(&reply.to_line().unwrap()).unwrap();
    assert_eq!(value["result"]["reply"]["kind"], "applied");
    assert!(
        value["result"]["reply"].get("entry").is_none(),
        "absent entry ids are not written"
    );
}

#[test]
fn a_supervisor_cannot_say_as_the_human() {
    for operation in operations().unwrap() {
        let allowed = !matches!(&operation, RoomRequest::Say { .. });
        assert_eq!(supervisor_may(&Command::Room(operation), &[]), allowed);
    }
}

#[test]
fn the_human_can_authenticate_every_room_operation_on_the_control_socket() {
    let owner = ControlToken::new("owner-test-token".to_owned());
    for operation in operations().unwrap() {
        let mut request = Request::new(RequestId(1), Client::Cli, Command::Room(operation));
        request.token = Some(owner.clone());
        assert_eq!(
            authorize(
                &request,
                Listener::Control,
                TokenRequirement::Required,
                &owner,
                &[],
                &[]
            ),
            Ok(Authority::Owner)
        );
    }
}

#[test]
fn a_team_run_cannot_reach_the_room() {
    let task: agent_core::ids::TaskId = "task-20261228-100000-abcd".parse().unwrap();
    let run: agent_core::ids::RunId = "run-20261228-100001-abcd".parse().unwrap();
    let token = ControlToken::new("run-test-token".to_owned());
    let owner = ControlToken::new("owner-test-token".to_owned());
    for operation in operations().unwrap() {
        for client in [Client::Cli, Client::Run { task: task.clone() }] {
            let mut request = Request::new(RequestId(1), client, Command::Room(operation.clone()));
            request.token = Some(token.clone());
            let runs = [LiveRun {
                task: &task,
                run: &run,
                token: &token,
            }];
            for listener in [Listener::Control, Listener::Supervisor] {
                let expected = match listener {
                    Listener::Control => Refusal::RunOnlyOwnGate {
                        task: task.clone(),
                        run: run.clone(),
                    },
                    Listener::Supervisor => Refusal::NotASupervisor,
                };
                assert_eq!(
                    authorize(&request, listener, TokenRequirement::Required, &owner, &runs, &[]),
                    Err(expected)
                );
            }
        }
    }
}

#[test]
fn room_messages_accept_16_kib_and_reject_one_more_byte_on_the_wire() {
    for text in ["x".repeat(16 * 1024), "é".repeat(8 * 1024)] {
        let request = Request::new(
            RequestId(1),
            Client::Cli,
            Command::Room(RoomRequest::Say {
                supervisor: None,
                text: text.clone().try_into().unwrap(),
                reply_to: None,
                request: None,
            }),
        );
        assert_eq!(Request::from_line(&request.to_line().unwrap()).unwrap(), request);
        let too_long = format!("{text}x");
        assert_eq!(agent_core::state::RoomText::try_from(too_long), Err(InvalidRoomText));
    }
}

#[test]
fn oversized_room_text_is_refused_when_decoding_every_write_action() {
    for action in ["say", "post", "pass"] {
        let field = if action == "pass" { "reason" } else { "text" };
        let mut operation = serde_json::json!({"command": "room", "action": action});
        operation[field] = serde_json::json!("x".repeat(16 * 1024 + 1));
        let line =
            serde_json::json!({"protocol": 3, "id": 1, "client": {"kind": "cli"}, "request": operation}).to_string();
        assert!(matches!(
            Request::from_line(&line),
            Err(agent_core::protocol::ProtocolError::Malformed { .. })
        ));
    }
}

#[test]
fn a_say_request_round_trips_reply_to_and_omits_it_when_absent() {
    let target: agent_core::state::RoomId = "M-42".parse().unwrap();
    let with_reply = Request::new(
        RequestId(1),
        Client::Cli,
        Command::Room(RoomRequest::Say {
            supervisor: None,
            text: "a) Ship now".to_owned().try_into().unwrap(),
            reply_to: Some(target.clone()),
            request: None,
        }),
    );
    let line = with_reply.to_line().unwrap();
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["request"]["reply_to"], "M-42");
    assert_eq!(Request::from_line(&line).unwrap(), with_reply);

    let without_reply = Request::new(
        RequestId(2),
        Client::Cli,
        Command::Room(RoomRequest::Say {
            supervisor: None,
            text: "plain note".to_owned().try_into().unwrap(),
            reply_to: None,
            request: None,
        }),
    );
    let omitted_line = without_reply.to_line().unwrap();
    let omitted_value: serde_json::Value = serde_json::from_str(&omitted_line).unwrap();
    assert!(
        omitted_value["request"].get("reply_to").is_none(),
        "absent reply_to must not be serialized: {omitted_line}"
    );
    assert_eq!(Request::from_line(&omitted_line).unwrap(), without_reply);
}
