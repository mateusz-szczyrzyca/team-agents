//! Plan-step arguments and delegation refusal decisions.

use super::*;

fn delegation() -> Delegation {
    Delegation {
        step: None,
        team: "team-20261206-143526-ab12".parse().unwrap(),
        requester: "member-1".parse().unwrap(),
        task: "task-20261206-143526-ab12".parse().unwrap(),
        repo: "example".parse().unwrap(),
        branch: "agents/example".parse().unwrap(),
        worktree: "/tmp/worktree".parse().unwrap(),
        dispatcher: "agent".parse().unwrap(),
        request: "Legacy request".to_owned(),
        context: "Legacy context".to_owned(),
    }
}

fn legacy_arguments() -> Vec<OsString> {
    [
        "--team",
        "team-20261206-143526-ab12",
        "--as",
        "member-1",
        "--task",
        "task-20261206-143526-ab12",
        "--repo",
        "example",
        "--branch",
        "agents/example",
        "--worktree",
        "/tmp/worktree",
        "--agent-cmd",
        "agent",
        "--home",
        "/tmp/home",
        "--request",
        "Legacy request",
        "--context",
        "Legacy context",
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

#[test]
fn no_step_preserves_legacy_delegation_arguments() {
    let delegation = delegation();
    assert_eq!(delegation.args(&"/tmp/home".parse().unwrap()).0, legacy_arguments());
}

#[test]
fn step_delegation_sends_every_field_as_a_separate_argument() {
    let mut delegation = delegation();
    delegation.step = Some(StepRequest {
        plan: "/tmp/worktree/.agent/plan.md".parse().unwrap(),
        step: "2.1".parse().unwrap(),
        files: "docs/guide.md, docs/żółć.md".to_owned(),
        check: "exists docs/guide.md".to_owned(),
        doing: "Write the guide.".to_owned(),
        goal: "Explain żółć".to_owned(),
        steps: "Write the guide\nCheck it".to_owned(),
        returns: "--a commit".to_owned(),
    });
    let mut expected = legacy_arguments();
    expected.extend(
        [
            "--plan",
            "/tmp/worktree/.agent/plan.md",
            "--for",
            "2.1",
            "--files",
            "docs/guide.md, docs/żółć.md",
            "--check",
            "exists docs/guide.md",
            "--do",
            "Write the guide.",
            "--goal",
            "Explain żółć",
            "--workdir",
            "/tmp/worktree",
            "--steps",
            "Write the guide\nCheck it",
            "--returns",
            "--a commit",
        ]
        .into_iter()
        .map(OsString::from),
    );
    assert_eq!(delegation.args(&"/tmp/home".parse().unwrap()).0, expected);
}

#[test]
fn no_free_worker_requires_invalid_state_and_the_bus_cause_message() {
    for message in [
        "delegate: no worker of your team is free now: do step 2.1 yourself, or ask again for a later step\n",
        "delegate: no worker of the pool is free now: do step 2.1 yourself, or ask again for a later step\n",
    ] {
        for exit in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 42] {
            let expected = if exit == 7 {
                DelegateRefusal::NoFreeWorker
            } else {
                DelegateRefusal::Other(message.to_owned())
            };
            assert_eq!(
                DelegateRefusal::from_failure(FailureClass::from_exit_code(exit), message),
                expected
            );
        }
    }
}

#[test]
fn unrated_results_require_invalid_state_and_the_bus_cause_message() {
    let message = "delegate: first rate your task's worker results — H1: delegation_feedback(id, verdict: used | corrected | discarded, note: what was wrong, for the last two)\n";
    for exit in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 42] {
        let expected = if exit == 7 {
            DelegateRefusal::UnratedResult
        } else {
            DelegateRefusal::Other(message.to_owned())
        };
        assert_eq!(
            DelegateRefusal::from_failure(FailureClass::from_exit_code(exit), message),
            expected
        );
    }
}

#[test]
fn other_refusals_preserve_the_entire_diagnostic() {
    for message in [
        "",
        "delegate: the step is already taken\n",
        "no worker of your team is free now:",
        "delegate: unknown input: no worker of your team is free now:",
    ] {
        assert_eq!(
            DelegateRefusal::from_failure(FailureClass::InvalidState, message),
            DelegateRefusal::Other(message.to_owned())
        );
    }
}

#[test]
fn delegation_errors_expose_the_refusal_without_losing_process_context() {
    let error = AgentBusError::Failed {
        command: BusCommand::Delegate,
        exit_code: 7,
        class: FailureClass::InvalidState,
        message: "delegate: no worker of your team is free now: do step 1.1 yourself".to_owned(),
    };
    assert_eq!(error.delegate_refusal(), Some(DelegateRefusal::NoFreeWorker));
    assert_eq!(error.class(), Some(FailureClass::InvalidState));
}

#[test]
fn other_commands_and_transport_errors_have_no_delegation_refusal() {
    let other = AgentBusError::Failed {
        command: BusCommand::HelperNext,
        exit_code: 7,
        class: FailureClass::InvalidState,
        message: "delegate: no worker of your team is free now:".to_owned(),
    };
    let transport = AgentBusError::Killed {
        command: BusCommand::Delegate,
        signal: 15,
    };
    assert_eq!(other.delegate_refusal(), None);
    assert_eq!(transport.delegate_refusal(), None);
}

#[test]
fn a_step_out_to_another_request_requires_conflict_and_the_bus_cause_message() {
    let message =
        "delegate: step 1.3 is with H85 already: wait for its result (wait_for_message), or ask for another step\n";
    for exit in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 42] {
        let expected = if exit == 6 {
            DelegateRefusal::StepOut
        } else {
            DelegateRefusal::Other(message.to_owned())
        };
        assert_eq!(
            DelegateRefusal::from_failure(FailureClass::from_exit_code(exit), message),
            expected
        );
    }
}
