//! Protocol 13 (`IdleCause`) negotiation, stripping for protocol <= 12, and `MemberSummary::of` population (R4).

use std::collections::BTreeMap;

use agent_core::config::RepoName;
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::protocol::{
    Client, Command, Frame, IDLE_CAUSE_PROTOCOL_VERSION, ItemCounts, MemberSummary, Reply, ReplyFormat, Request,
    RequestId, Response, StatusRequest, TeamSummary,
};
use agent_core::state::{Crew, IdleCause, Member, MergeMode, Participant, StopCause, TaskListText, Team, Timestamp};
use agent_core::status::TaskStatus;

const OLDER_FORMATS: &[(ReplyFormat, u32)] = &[
    (ReplyFormat::Legacy, 3),
    (ReplyFormat::Split, 4),
    (ReplyFormat::Plan, 5),
    (ReplyFormat::Executor, 6),
    (ReplyFormat::Versions, 7),
    (ReplyFormat::FailedReason, 8),
    (ReplyFormat::Swap, 10),
    (ReplyFormat::Shares, 11),
    (ReplyFormat::Resume, 12),
];

fn member_summary(idle: Option<IdleCause>) -> Result<MemberSummary, Box<dyn std::error::Error>> {
    Ok(MemberSummary {
        task: "task-20261208-191135-a1b2".parse()?,
        agent: Participant::Normal("codex-1".parse()?),
        role: Role::Member,
        status: TaskStatus::Stopped,
        open_question: None,
        new_sessions: None,
        held_by: None,
        returned: None,
        waits_for: None,
        failed_reason: None,
        idle,
        answered: Vec::new(),
    })
}

fn team_summary(idle: Option<IdleCause>) -> Result<TeamSummary, Box<dyn std::error::Error>> {
    Ok(TeamSummary {
        id: "team-20261208-191135-a1b2".parse()?,
        repo: "sample".parse()?,
        short_desc: None,
        created_at: "2026-12-08T19:11:35Z".parse()?,
        merge: MergeMode::Autopilot,
        items: ItemCounts::default(),
        rounds: Vec::new(),
        splits: Vec::new(),
        part_assignments: BTreeMap::new(),
        tier_waits: BTreeMap::new(),
        members: vec![member_summary(idle)?],
        activities: Vec::new(),
        task_plans: BTreeMap::new(),
        shares: Vec::new(),
        start_hold: None,
        acceptance: None,
    })
}

#[test]
fn member_summary_of_populates_idle_from_member() {
    let task: TaskId = "task-20261208-191135-c3d4".parse().expect("task id");
    let agent: AgentName = "codex-1".parse().expect("agent name");
    let mut member = Member::new(task, Participant::Normal(agent));
    member.set_idle(Some(IdleCause::Stopped(StopCause::OutsideRound)));
    member.transition(TaskStatus::Stopped).expect("Queued -> Stopped");

    let team = Team::new(
        "team-20261208-191135-c3d4".parse::<TeamId>().expect("team id"),
        "sample".parse::<RepoName>().expect("repo"),
        "2026-12-08T19:11:35Z".parse::<Timestamp>().expect("timestamp"),
        MergeMode::Autopilot,
        TaskListText::new("1. Work\n[ ] 1.1 Item\n".to_owned()).expect("task list"),
        Crew::solo(member).expect("crew"),
    );

    let summary = TeamSummary::from(&team);
    assert_eq!(summary.members.len(), 1);
    assert_eq!(
        summary.members[0].idle,
        Some(IdleCause::Stopped(StopCause::OutsideRound))
    );
}

#[test]
fn protocol_thirteen_carries_idle_and_older_replies_without_idle_load_none() {
    let request = Request::new(
        RequestId(1),
        Client::Cli,
        Command::Status(StatusRequest { target: None }),
    );
    let request_wire = request
        .to_line_for(ReplyFormat::IdleCause)
        .expect("encode protocol 13 request");
    let request_json: serde_json::Value = serde_json::from_str(&request_wire).expect("parse request json");
    assert_eq!(request_json["protocol"], serde_json::json!(IDLE_CAUSE_PROTOCOL_VERSION));
    assert_eq!(
        Request::from_line_negotiated(&request_wire).expect("decode protocol 13 request"),
        (request, ReplyFormat::IdleCause)
    );

    let frame = Frame::Response(Response::ok(
        RequestId(1),
        Reply::Teams {
            teams: vec![team_summary(Some(IdleCause::Stopped(StopCause::OutsideRound))).expect("summary")],
        },
    ));
    let frame_wire = frame
        .to_line_for(ReplyFormat::IdleCause)
        .expect("encode protocol 13 frame");
    let frame_json: serde_json::Value = serde_json::from_str(&frame_wire).expect("parse frame json");
    assert_eq!(frame_json["protocol"], serde_json::json!(IDLE_CAUSE_PROTOCOL_VERSION));
    assert_eq!(
        frame_json["result"]["reply"]["teams"][0]["members"][0]["idle"],
        serde_json::json!("outside_round")
    );
    assert_eq!(
        Frame::from_line_negotiated(&frame_wire).expect("decode protocol 13 frame"),
        frame
    );

    // An older daemon reply without `idle` still deserializes with `idle: None`.
    let without_idle_wire = frame
        .to_line_for(ReplyFormat::Resume)
        .expect("encode protocol 12 frame");
    let decoded = Frame::from_line_negotiated(&without_idle_wire).expect("decode protocol 12 frame");
    assert_eq!(
        decoded,
        Frame::Response(Response::ok(
            RequestId(1),
            Reply::Teams {
                teams: vec![team_summary(None).expect("summary")],
            },
        ))
    );
}

#[test]
fn protocols_up_to_twelve_strip_idle_for_older_clients() {
    let frame = Frame::Response(Response::ok(
        RequestId(2),
        Reply::Teams {
            teams: vec![team_summary(Some(IdleCause::Stopped(StopCause::OutsideRound))).expect("summary")],
        },
    ));

    for &(format, expected_protocol) in OLDER_FORMATS {
        let wire = frame.to_line_for(format).expect("encode older frame");
        let value: serde_json::Value = serde_json::from_str(&wire).expect("parse older frame");
        assert_eq!(value["protocol"], serde_json::json!(expected_protocol));
        assert!(
            value["result"]["reply"]["teams"][0]["members"][0].get("idle").is_none(),
            "format {format:?} (protocol {expected_protocol}) must strip `idle`"
        );
    }
}
