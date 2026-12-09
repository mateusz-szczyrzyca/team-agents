//! Tests for [`Member::idle`], [`Member::set_idle`], serialization, and transition clearing (R2, R6).

use super::{Member, Participant};
use crate::ids::{AgentName, TaskId};
use crate::state::{IdleCause, StopCause};
use crate::status::TaskStatus;

fn legacy_member_json() -> &'static str {
    r#"{
        "task": "task-20261208-191135-aaaa",
        "agent": { "tier": "normal", "name": "codex-1" },
        "status": "stopped",
        "runs": [],
        "questions": []
    }"#
}

#[test]
fn legacy_member_without_idle_loads_none_and_omits_field() {
    let member: Member = serde_json::from_str(legacy_member_json()).expect("legacy member loads");
    assert_eq!(member.idle(), None);

    let value = serde_json::to_value(&member).expect("serialize member");
    assert!(value.get("idle").is_none(), "None idle must be omitted from JSON");
}

#[test]
fn member_with_idle_outside_round_round_trips_and_rejects_nonsense() {
    let with_idle = r#"{
        "task": "task-20261208-191135-aaaa",
        "agent": { "tier": "normal", "name": "codex-1" },
        "status": "stopped",
        "idle": "outside_round",
        "runs": [],
        "questions": []
    }"#;
    let member: Member = serde_json::from_str(with_idle).expect("member with idle loads");
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::OutsideRound)));

    let value = serde_json::to_value(&member).expect("serialize member");
    assert_eq!(value.get("idle"), Some(&serde_json::json!("outside_round")));

    let nonsense = r#"{
        "task": "task-20261208-191135-aaaa",
        "agent": { "tier": "normal", "name": "codex-1" },
        "status": "stopped",
        "idle": "nonsense",
        "runs": [],
        "questions": []
    }"#;
    let err = serde_json::from_str::<Member>(nonsense).expect_err("unknown idle cause must fail to load");
    assert_eq!(err.classify(), serde_json::error::Category::Data, "{err}");
}

#[test]
fn transition_clears_idle_except_to_stopped_or_waiting() {
    let task: TaskId = "task-20261208-191135-bbbb".parse().expect("task id");
    let agent = Participant::Normal("codex-1".parse::<AgentName>().expect("agent name"));
    let mut member = Member::new(task, agent);
    assert_eq!(member.idle(), None);

    member.set_idle(Some(IdleCause::Stopped(StopCause::OutsideRound)));
    member.transition(TaskStatus::Stopped).expect("Queued -> Stopped");
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::OutsideRound)));

    member.transition(TaskStatus::Queued).expect("Stopped -> Queued");
    assert_eq!(member.idle(), None);

    member.transition(TaskStatus::Running).expect("Queued -> Running");
    member.set_idle(Some(IdleCause::Sleeping));
    member.transition(TaskStatus::Waiting).expect("Running -> Waiting");
    assert_eq!(member.idle(), Some(IdleCause::Sleeping));

    member.transition(TaskStatus::Queued).expect("Waiting -> Queued");
    assert_eq!(member.idle(), None);
}
