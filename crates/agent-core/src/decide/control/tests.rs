//! Unit tests of the control authorization: what authority a request gets and who that says decided.

use super::{Authority, DecidedBy, Refusal, SupervisorRequestOutcome};
use crate::config::Permission;
use crate::ids::{RunId, SupervisorName, TaskId};

#[test]
fn each_authority_decides_as_its_kind() {
    let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    let run: RunId = "run-20261111-193001-r4b7".parse().unwrap();
    assert_eq!(DecidedBy::from(&Authority::Owner), DecidedBy::Human);
    assert_eq!(DecidedBy::from(&Authority::Legacy), DecidedBy::Human);
    assert_eq!(
        DecidedBy::from(&Authority::Run {
            task: task.clone(),
            run,
        }),
        DecidedBy::Run { task }
    );
}

#[test]
fn a_supervisor_authority_decides_as_the_supervisor() {
    let name: SupervisorName = "alpha".parse().unwrap();
    assert_eq!(
        DecidedBy::from(&Authority::Supervisor { name: name.clone() }),
        DecidedBy::Supervisor { name }
    );
}

#[test]
fn every_supervisor_refusal_has_its_own_audit_outcome() {
    let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    let run: RunId = "run-20261111-193001-r4b7".parse().unwrap();
    let name: SupervisorName = "alpha".parse().unwrap();
    for (outcome, text) in [
        (SupervisorRequestOutcome::Served, "served"),
        (
            SupervisorRequestOutcome::RefusedWithoutAToken,
            "refused_without_a_token",
        ),
        (SupervisorRequestOutcome::RefusedPermission, "refused_permission"),
        (SupervisorRequestOutcome::RefusedHumanOnly, "refused_human_only"),
        (SupervisorRequestOutcome::Refused, "refused"),
    ] {
        assert_eq!(outcome.as_str(), text);
    }
    for (refusal, outcome) in [
        (Refusal::InvalidOwnerToken, SupervisorRequestOutcome::Refused),
        (
            Refusal::RunOnlyOwnGate {
                task: task.clone(),
                run,
            },
            SupervisorRequestOutcome::Refused,
        ),
        (Refusal::NotASupervisor, SupervisorRequestOutcome::RefusedWithoutAToken),
        (
            Refusal::SupervisorTokenOnControl { name },
            SupervisorRequestOutcome::Refused,
        ),
        (
            Refusal::HumanOnly {
                reason: "question 1 is a checks question".to_owned(),
            },
            SupervisorRequestOutcome::RefusedHumanOnly,
        ),
        (
            Refusal::NotPermitted {
                command: "notify",
                permission: Some(Permission::Notify),
            },
            SupervisorRequestOutcome::RefusedPermission,
        ),
        (
            Refusal::NotPermitted {
                command: "gate",
                permission: None,
            },
            SupervisorRequestOutcome::RefusedPermission,
        ),
    ] {
        assert_eq!(refusal.supervisor_request_outcome(), outcome, "{refusal:?}");
    }
}
