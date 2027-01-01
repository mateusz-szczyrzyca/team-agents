//! Tests for the swap command and swap refusal protocol types.

use crate::ids::{AgentName, RoundId, TaskId, TeamId};
use crate::kinds::Role;
use crate::protocol::{AddRequest, Command, Reply, SwapRefusal, SwapRequest};

fn task() -> TaskId {
    "task-20261120-144101-r7q2".parse().unwrap()
}

fn agent(name: &str) -> AgentName {
    name.parse().unwrap()
}

fn team() -> TeamId {
    "team-20261120-144101-r7q2".parse().unwrap()
}

#[test]
fn swap_request_round_trips() {
    let request = SwapRequest {
        task: task(),
        agent: agent("claude-9"),
    };

    let json = serde_json::to_string(&request).expect("serializes to json");
    let back: SwapRequest = serde_json::from_str(&json).expect("deserializes from json");
    assert_eq!(request, back);

    let command = Command::Swap(request);
    let cmd_json = serde_json::to_string(&command).expect("command serializes to json");
    assert!(cmd_json.contains("\"command\":\"swap\""));
    let cmd_back: Command = serde_json::from_str(&cmd_json).expect("command deserializes from json");
    assert_eq!(command, cmd_back);
}

#[test]
fn every_swap_refusal_round_trips() {
    let refusals = [
        SwapRefusal::UnknownAgent { agent: agent("glm-9") },
        SwapRefusal::SameHolder {
            task: task(),
            agent: agent("claude-1"),
        },
        SwapRefusal::InTeam {
            agent: agent("claude-2"),
            team: team(),
            task: task(),
        },
        SwapRefusal::InRun {
            agent: agent("claude-2"),
            task: task(),
        },
        SwapRefusal::Worker { agent: agent("glm-1") },
        SwapRefusal::Role {
            task: task(),
            role: Role::Reviewer,
        },
        SwapRefusal::Done { task: task() },
    ];

    for refusal in &refusals {
        let json = serde_json::to_string(refusal).expect("refusal serializes to json");
        assert!(json.contains("\"refusal\":"), "expected refusal tag in {json}");
        let back: SwapRefusal = serde_json::from_str(&json).expect("refusal deserializes from json");
        assert_eq!(refusal, &back);
    }
}

#[test]
fn every_swap_refusal_converts_to_failure() {
    use crate::protocol::{Failure, FailureKind};

    let invalid_cases = [
        SwapRefusal::UnknownAgent { agent: agent("glm-9") },
        SwapRefusal::Worker { agent: agent("glm-1") },
    ];
    for refusal in invalid_cases {
        let failure = Failure::from(refusal.clone());
        assert_eq!(failure.kind, FailureKind::Invalid);
        assert_eq!(failure.message, refusal.to_string());
    }

    let conflict_cases = [
        SwapRefusal::SameHolder {
            task: task(),
            agent: agent("claude-1"),
        },
        SwapRefusal::InTeam {
            agent: agent("claude-2"),
            team: team(),
            task: task(),
        },
        SwapRefusal::InRun {
            agent: agent("claude-2"),
            task: task(),
        },
        SwapRefusal::Role {
            task: task(),
            role: Role::Reviewer,
        },
        SwapRefusal::Done { task: task() },
    ];
    for refusal in conflict_cases {
        let failure = Failure::from(refusal.clone());
        assert_eq!(failure.kind, FailureKind::Conflict);
        assert_eq!(failure.message, refusal.to_string());
    }
}

#[test]
fn swap_protocol_version_negotiation_and_round_trip() {
    use crate::protocol::{
        Client, Frame, ProtocolError, Reply, ReplyFormat, Request, RequestId, Response, SWAP_PROTOCOL_VERSION,
        UnsupportedVersion,
    };

    let request = Request::new(
        RequestId(1),
        Client::Cli,
        Command::Swap(SwapRequest {
            task: task(),
            agent: agent("claude-9"),
        }),
    );
    let request_wire = request.to_line_for(ReplyFormat::Swap).unwrap();
    let request_json: serde_json::Value = serde_json::from_str(&request_wire).unwrap();
    assert_eq!(request_json["protocol"], SWAP_PROTOCOL_VERSION);
    assert_eq!(
        Request::from_line_negotiated(&request_wire).unwrap(),
        (request, ReplyFormat::Swap)
    );

    let frame = Frame::Response(Response::ok(
        RequestId(1),
        Reply::Applied {
            tasks: vec![task()],
            entry: None,
        },
    ));
    let frame_wire = frame.to_line_for(ReplyFormat::Swap).unwrap();
    let frame_json: serde_json::Value = serde_json::from_str(&frame_wire).unwrap();
    assert_eq!(frame_json["protocol"], SWAP_PROTOCOL_VERSION);
    assert_eq!(Frame::from_line_negotiated(&frame_wire).unwrap(), frame);

    // An older decoder expecting PROTOCOL_VERSION (3) returns UnsupportedVersion:
    assert!(matches!(
        Request::from_line(&request_wire),
        Err(ProtocolError::UnsupportedVersion(UnsupportedVersion { found })) if found == u64::from(SWAP_PROTOCOL_VERSION)
    ));
}

fn round() -> RoundId {
    "round-20261120-144101-r7q2".parse().unwrap()
}

#[test]
fn an_add_request_round_trips_with_its_field_names() {
    let command = Command::Add(AddRequest {
        round: round(),
        agent: agent("claude-9"),
    });

    let json = serde_json::to_value(&command).expect("command serializes to json");
    assert_eq!(
        json,
        serde_json::json!({"command": "add", "round": "round-20261120-144101-r7q2", "agent": "claude-9"})
    );
    let back: Command = serde_json::from_value(json).expect("command deserializes from json");
    assert_eq!(command, back);

    let extra = serde_json::json!({
        "command": "add", "round": "round-20261120-144101-r7q2", "agent": "claude-9", "task": "task-20261120-144101-r7q2"
    });
    let err = serde_json::from_value::<Command>(extra).expect_err("an unknown field is refused");
    assert_eq!(err.classify(), serde_json::error::Category::Data);
}

#[test]
fn an_added_reply_round_trips() {
    let reply = Reply::Added {
        team: team(),
        task: task(),
        round: round(),
        became_coordinator: true,
        lead: agent("claude-1"),
    };

    let json = serde_json::to_string(&reply).expect("reply serializes to json");
    let back: Reply = serde_json::from_str(&json).expect("reply deserializes from json");
    assert_eq!(reply, back);
}

#[test]
fn every_add_refusal_has_its_line_and_kind() {
    use crate::protocol::{AddRefusal, Failure, FailureKind};

    let cases = [
        (
            AddRefusal::UnknownRound { round: round() },
            "unknown round round-20261120-144101-r7q2",
            FailureKind::NotFound,
        ),
        (
            AddRefusal::RoundClosed { round: round() },
            "round-20261120-144101-r7q2 is closed: add an agent to an open round",
            FailureKind::Conflict,
        ),
        (
            AddRefusal::TeamStopped { team: team() },
            "team-20261120-144101-r7q2 is stopped: resume it first",
            FailureKind::Conflict,
        ),
        (
            AddRefusal::TeamPaused { team: team() },
            "team-20261120-144101-r7q2 is paused: unpause it first",
            FailureKind::Conflict,
        ),
        (
            AddRefusal::UnknownAgent { agent: agent("glm-9") },
            "unknown agent glm-9: it is not in agents.toml",
            FailureKind::Invalid,
        ),
        (
            AddRefusal::Worker { agent: agent("glm-1") },
            "glm-1 is a worker of [tiers] workers: workers serve every team through delegate",
            FailureKind::Invalid,
        ),
        (
            AddRefusal::InTeam {
                agent: agent("claude-2"),
                team: team(),
                task: task(),
            },
            "claude-2 is already in team-20261120-144101-r7q2 as task-20261120-144101-r7q2",
            FailureKind::Conflict,
        ),
        (
            AddRefusal::InOtherTeam {
                agent: agent("claude-2"),
                task: task(),
                team: team(),
            },
            "claude-2 holds task-20261120-144101-r7q2 in team-20261120-144101-r7q2: add it when that team ends",
            FailureKind::Conflict,
        ),
        (
            AddRefusal::InRun {
                agent: agent("claude-2"),
                task: task(),
            },
            "claude-2 runs task-20261120-144101-r7q2 now: add it when it is free",
            FailureKind::Conflict,
        ),
        (
            AddRefusal::Unavailable {
                agent: agent("claude-2"),
            },
            "claude-2 takes no new work now: its provider or account is paused",
            FailureKind::Conflict,
        ),
    ];
    for (refusal, line, kind) in cases {
        assert_eq!(refusal.to_string(), line);
        let failure = Failure::from(refusal);
        assert_eq!(failure.kind, kind, "{line}");
        assert_eq!(failure.message, line);
    }
}
