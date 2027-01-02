//! `drain_for_restart`: its lease in the request, and the same authorization as `restart_check`.

use agent_core::config::Permission;
use agent_core::decide::control::{
    Authority, Listener, LiveRun, Refusal, TokenRequirement, authorize, permit_supervisor,
};
use agent_core::ids::SupervisorName;
use agent_core::protocol::{Client, Command, ControlToken, Request, RequestId};

/// Every permission a supervisor may be granted.
const ALL_PERMISSIONS: [Permission; 12] = [
    Permission::Run,
    Permission::Answer,
    Permission::Stop,
    Permission::Pause,
    Permission::Unpause,
    Permission::Resume,
    Permission::Renew,
    Permission::Say,
    Permission::Remove,
    Permission::Swap,
    Permission::Add,
    Permission::Accept,
];

#[test]
fn drain_for_restart_serializes_and_names_its_command() {
    let command = Command::DrainForRestart { lease_seconds: 60 };
    assert_eq!(command.name(), "drain_for_restart");

    let request = Request::new(RequestId(1), Client::Cli, command.clone());
    let line = request.to_line().unwrap();
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["request"]["command"], "drain_for_restart");
    assert_eq!(value["request"]["lease_seconds"], 60);

    let read = Request::from_line(&line).unwrap();
    assert_eq!(read.command, command);
}

#[test]
fn no_supervisor_may_send_drain_for_restart() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let request = Request::new(
        RequestId(1),
        Client::Cli,
        Command::DrainForRestart { lease_seconds: 60 },
    );
    let authority = Authority::Supervisor { name: alpha };

    for permissions in [&ALL_PERMISSIONS[..], &[]] {
        let refusal =
            permit_supervisor(authority.clone(), &request, permissions).expect_err("no supervisor may ask for a drain");
        assert!(
            matches!(
                refusal,
                Refusal::NotPermitted {
                    command: "drain_for_restart",
                    permission: None
                }
            ),
            "{refusal:?}"
        );
    }
}

#[test]
fn a_live_run_may_not_ask_for_a_drain_and_the_owner_may() {
    let owner = ControlToken::new("owner-test-credential".to_owned());
    let run_token = ControlToken::new("live-run-test-credential".to_owned());
    let task = "task-20261111-193002-k3x9".parse().unwrap();
    let run = "run-20261111-193004-a1b2".parse().unwrap();
    let runs = [LiveRun {
        task: &task,
        run: &run,
        token: &run_token,
    }];
    let mut request = Request::new(
        RequestId(1),
        Client::Cli,
        Command::DrainForRestart { lease_seconds: 60 },
    );

    for requirement in [TokenRequirement::Optional, TokenRequirement::Required] {
        request.token = Some(run_token.clone());
        assert_eq!(
            authorize(&request, Listener::Control, requirement, &owner, &runs, &[]),
            Err(Refusal::RunOnlyOwnGate {
                task: task.clone(),
                run: run.clone(),
            })
        );

        request.token = Some(owner.clone());
        assert_eq!(
            authorize(&request, Listener::Control, requirement, &owner, &runs, &[]),
            Ok(Authority::Owner)
        );
    }
}
