//! The policy grants a live run only its own gate, independently of dispatch and I/O.

use std::collections::BTreeSet;

use agent_core::config::Permission;
use agent_core::decide::control::{
    Authority, Listener, LiveRun, LiveSupervisor, Refusal, TokenRequirement, authorize, permit_supervisor,
};
use agent_core::ids::SupervisorName;
use agent_core::protocol::{Client, Command, ControlToken, GateRequest, ProtocolError, Request};
use serde_json::json;

/// The gate task in the baseline request fixture.
const TASK: &str = "task-20261111-193002-k3x9";
/// A different task used for identity and target mismatches.
const OTHER: &str = "task-20261111-193003-a1b2";

/// Includes the baseline commands plus the variants added since that fixture.
fn requests() -> Result<Vec<Request>, ProtocolError> {
    let mut requests = include_str!("fixtures/protocol-v3-requests.jsonl")
        .lines()
        .map(Request::from_line)
        .collect::<Result<Vec<_>, _>>()?;
    for command in [
        json!({"command":"renew", "target":{"task":TASK}}),
        json!({"command":"remove", "team":"team-20261111-193000-a1b2"}),
        json!({"command":"swap", "task":TASK, "agent":"codex-1"}),
        json!({"command":"add", "round":"round-20261111-193001-a1b2", "agent":"codex-1"}),
        json!({"command":"restart_check"}),
        json!({"command":"accept", "team":"team-20261111-193000-a1b2"}),
        json!({"command":"resource_run", "task":TASK, "name":"rp2350", "argv":["true"]}),
    ] {
        requests.push(Request::from_line(
            &json!({"protocol":3,"id":1,"client":{"kind":"cli"},"request":command}).to_string(),
        )?);
    }
    Ok(requests)
}

/// Exhaustiveness makes a newly added command require a policy test case.
fn command_index(command: &Command) -> usize {
    match command {
        Command::Run(_) => 0,
        Command::Status(_) => 1,
        Command::Show(_) => 2,
        Command::Answer(_) => 3,
        Command::Stop(_) => 4,
        Command::Pause(_) => 5,
        Command::Unpause(_) => 6,
        Command::Resume(_) => 7,
        Command::Renew(_) => 8,
        Command::Say(_) => 9,
        Command::Gate(_) => 10,
        Command::Subscribe(_) => 11,
        Command::Remove(_) => 12,
        Command::Swap(_) => 13,
        Command::Add(_) => 14,
        Command::Accept(_) => 15,
        Command::RestartCheck => 16,
        Command::ResourceRun(_) => 17,
        Command::WorkerRequests(_) => 18,
        Command::Unhold(_) => 19,
        Command::Notify(_) => 20,
        Command::History(_) => 21,
        Command::Room(_) => 22,
        Command::Vote { .. } => 23,
        Command::Proposals => 24,
        Command::HistoryView(_) => 25,
        Command::DrainForRestart { .. } => 26,
    }
}

#[test]
fn human_credentials_and_legacy_mode_are_checked_for_every_command() {
    let owner = ControlToken::new("owner-test-credential".to_owned());
    let wrong = ControlToken::new("wrong-test-credential".to_owned());
    let requests = requests().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|r| command_index(&r.command))
            .collect::<BTreeSet<_>>(),
        (0..18).collect()
    );
    for mut request in requests {
        for requirement in [TokenRequirement::Optional, TokenRequirement::Required] {
            for client in [
                Client::Cli,
                Client::Dashboard {
                    login: "żaneta@example.com".parse().unwrap(),
                },
            ] {
                request.client = client;
                let missing = match requirement {
                    TokenRequirement::Optional => Ok(Authority::Legacy),
                    TokenRequirement::Required => Err(Refusal::InvalidOwnerToken),
                };
                for (token, expected) in [
                    (None, missing),
                    (Some(owner.clone()), Ok(Authority::Owner)),
                    (Some(wrong.clone()), Err(Refusal::InvalidOwnerToken)),
                ] {
                    request.token = token;
                    assert_eq!(
                        authorize(&request, Listener::Control, requirement, &owner, &[], &[]),
                        expected,
                        "{request:?}"
                    );
                }
            }
            request.client = Client::Run {
                task: TASK.parse().unwrap(),
            };
            for token in [None, Some(owner.clone()), Some(wrong.clone())] {
                request.token = token;
                assert_eq!(
                    authorize(&request, Listener::Control, requirement, &owner, &[], &[]),
                    Err(Refusal::InvalidOwnerToken)
                );
            }
        }
    }
}

#[test]
fn a_live_run_can_request_only_its_gate_for_every_client_and_command() {
    let owner = ControlToken::new("owner-test-credential".to_owned());
    let token = ControlToken::new("live-run-test-credential".to_owned());
    let task = TASK.parse().unwrap();
    let run = "run-20261111-193004-a1b2".parse().unwrap();
    let runs = [LiveRun {
        task: &task,
        run: &run,
        token: &token,
    }];
    let denied = Refusal::RunOnlyOwnGate {
        task: task.clone(),
        run: run.clone(),
    };
    for mut request in requests().unwrap() {
        for requirement in [TokenRequirement::Optional, TokenRequirement::Required] {
            for client in [
                Client::Cli,
                Client::Dashboard {
                    login: "żaneta@example.com".parse().unwrap(),
                },
                Client::Run { task: task.clone() },
                Client::Run {
                    task: OTHER.parse().unwrap(),
                },
            ] {
                let own_identity = client
                    != (Client::Run {
                        task: OTHER.parse().unwrap(),
                    });
                request.client = client;
                request.token = Some(token.clone());
                let expected = if matches!(command_index(&request.command), 10 | 17) && own_identity {
                    Ok(Authority::Run {
                        task: task.clone(),
                        run: run.clone(),
                    })
                } else {
                    Err(denied.clone())
                };
                assert_eq!(
                    authorize(&request, Listener::Control, requirement, &owner, &runs, &[]),
                    expected,
                    "{request:?}"
                );
            }
        }
    }
    let mut request = requests().unwrap().remove(0);
    request.client = Client::Run { task: task.clone() };
    request.token = Some(token.clone());
    request.command = Command::Gate(GateRequest {
        task: OTHER.parse().unwrap(),
    });
    assert_eq!(
        authorize(
            &request,
            Listener::Control,
            TokenRequirement::Optional,
            &owner,
            &runs,
            &[]
        ),
        Err(denied)
    );
}

#[test]
fn ended_and_pre_restart_tokens_are_refused_while_a_new_live_run_is_accepted() {
    let owner = ControlToken::new("new-owner-test-credential".to_owned());
    let old_owner = ControlToken::new("old-owner-test-credential".to_owned());
    let old_token = ControlToken::new("ended-run-test-credential".to_owned());
    let token = ControlToken::new("new-run-test-credential".to_owned());
    let task = TASK.parse().unwrap();
    let run = "run-20261111-193005-a1b2".parse().unwrap();
    let runs = [LiveRun {
        task: &task,
        run: &run,
        token: &token,
    }];
    let mut request = requests().unwrap().remove(0);
    request.command = Command::Gate(GateRequest { task: task.clone() });
    for requirement in [TokenRequirement::Optional, TokenRequirement::Required] {
        for client in [Client::Cli, Client::Run { task: task.clone() }] {
            request.client = client;
            for stale in [&old_token, &old_owner, &token] {
                request.token = Some(stale.clone());
                assert_eq!(
                    authorize(&request, Listener::Control, requirement, &owner, &[], &[]),
                    Err(Refusal::InvalidOwnerToken)
                );
            }
            request.token = Some(old_token.clone());
            assert_eq!(
                authorize(&request, Listener::Control, requirement, &owner, &runs, &[]),
                Err(Refusal::InvalidOwnerToken)
            );
            request.token = Some(token.clone());
            assert_eq!(
                authorize(&request, Listener::Control, requirement, &owner, &runs, &[]),
                Ok(Authority::Run {
                    task: task.clone(),
                    run: run.clone()
                })
            );
        }
    }
}

#[test]
fn live_run_credentials_take_precedence_over_a_colliding_owner_value() {
    let token = ControlToken::new("colliding-test-credential".to_owned());
    let task = TASK.parse().unwrap();
    let run = "run-20261111-193005-a1b2".parse().unwrap();
    let runs = [LiveRun {
        task: &task,
        run: &run,
        token: &token,
    }];
    let mut request = requests().unwrap().remove(0);
    request.client = Client::Cli;
    request.token = Some(token.clone());
    assert_eq!(
        authorize(
            &request,
            Listener::Control,
            TokenRequirement::Optional,
            &token,
            &runs,
            &[]
        ),
        Err(Refusal::RunOnlyOwnGate {
            task: task.clone(),
            run: run.clone()
        })
    );
    request.command = Command::Gate(GateRequest { task: task.clone() });
    assert_eq!(
        authorize(
            &request,
            Listener::Control,
            TokenRequirement::Required,
            &token,
            &runs,
            &[]
        ),
        Ok(Authority::Run { task, run })
    );
}

/// `worker_requests` is the commit guard's command: authorized exactly like a gate of one's own task, so that a run
/// can read the worker requests of its own task and no other task's.
#[test]
fn a_run_may_ask_for_the_worker_requests_of_its_own_task_and_of_no_other() {
    let owner = ControlToken::new("owner-test-credential".to_owned());
    let token = ControlToken::new("live-run-test-credential".to_owned());
    let task = TASK.parse().unwrap();
    let run = "run-20261111-193004-a1b2".parse().unwrap();
    let runs = [LiveRun {
        task: &task,
        run: &run,
        token: &token,
    }];
    let mut request = requests().unwrap().remove(0);

    request.client = Client::Run { task: task.clone() };
    request.token = Some(token.clone());
    request.command = Command::WorkerRequests(agent_core::protocol::WorkerRequestsRequest { task: task.clone() });
    assert_eq!(
        authorize(
            &request,
            Listener::Control,
            TokenRequirement::Optional,
            &owner,
            &runs,
            &[]
        ),
        Ok(Authority::Run {
            task: task.clone(),
            run: run.clone()
        })
    );

    request.command = Command::WorkerRequests(agent_core::protocol::WorkerRequestsRequest {
        task: OTHER.parse().unwrap(),
    });
    assert_eq!(
        authorize(
            &request,
            Listener::Control,
            TokenRequirement::Optional,
            &owner,
            &runs,
            &[]
        ),
        Err(Refusal::RunOnlyOwnGate {
            task: task.clone(),
            run: run.clone()
        })
    );

    // A claim of the other task under the run's own credential is refused like any other mismatch.
    request.client = Client::Run {
        task: OTHER.parse().unwrap(),
    };
    request.command = Command::WorkerRequests(agent_core::protocol::WorkerRequestsRequest {
        task: OTHER.parse().unwrap(),
    });
    assert_eq!(
        authorize(
            &request,
            Listener::Control,
            TokenRequirement::Optional,
            &owner,
            &runs,
            &[]
        ),
        Err(Refusal::RunOnlyOwnGate {
            task: task.clone(),
            run: run.clone()
        })
    );
}

#[test]
fn credentials_select_their_actual_run_among_multiple_live_runs() {
    let owner = ControlToken::new("owner-test-credential".to_owned());
    let first_token = ControlToken::new("first-run-test-credential".to_owned());
    let second_token = ControlToken::new("second-run-test-credential".to_owned());
    let first_task = TASK.parse().unwrap();
    let second_task = OTHER.parse().unwrap();
    let first_run = "run-20261111-193004-a1b2".parse().unwrap();
    let second_run = "run-20261111-193005-a1b2".parse().unwrap();
    let runs = [
        LiveRun {
            task: &first_task,
            run: &first_run,
            token: &first_token,
        },
        LiveRun {
            task: &second_task,
            run: &second_run,
            token: &second_token,
        },
    ];
    let mut request = requests().unwrap().remove(0);
    for live in &runs {
        request.client = Client::Run {
            task: live.task.clone(),
        };
        request.token = Some(live.token.clone());
        request.command = Command::Gate(GateRequest {
            task: live.task.clone(),
        });
        assert_eq!(
            authorize(
                &request,
                Listener::Control,
                TokenRequirement::Required,
                &owner,
                &runs,
                &[]
            ),
            Ok(Authority::Run {
                task: live.task.clone(),
                run: live.run.clone()
            })
        );
    }
}

#[test]
fn a_supervisor_token_is_a_supervisor_on_its_socket() {
    let owner = ControlToken::new("owner-test-credential".to_owned());
    let alpha_token = ControlToken::new("alpha-supervisor-test-credential".to_owned());
    let beta_token = ControlToken::new("beta-supervisor-test-credential".to_owned());
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let beta: SupervisorName = "beta".parse().unwrap();
    let supervisors = [
        LiveSupervisor {
            name: &alpha,
            token: &alpha_token,
        },
        LiveSupervisor {
            name: &beta,
            token: &beta_token,
        },
    ];
    for mut request in requests().unwrap() {
        for requirement in [TokenRequirement::Optional, TokenRequirement::Required] {
            for client in [
                Client::Cli,
                Client::Dashboard {
                    login: "żaneta@example.com".parse().unwrap(),
                },
            ] {
                request.client = client;
                for (token, name) in [(&alpha_token, &alpha), (&beta_token, &beta)] {
                    request.token = Some(token.clone());
                    assert_eq!(
                        authorize(&request, Listener::Supervisor, requirement, &owner, &[], &supervisors),
                        Ok(Authority::Supervisor { name: name.clone() }),
                        "{request:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn the_supervisor_socket_refuses_the_owner_and_runs_and_no_token() {
    let owner = ControlToken::new("owner-test-credential".to_owned());
    let run_token = ControlToken::new("live-run-test-credential".to_owned());
    let wrong = ControlToken::new("wrong-test-credential".to_owned());
    let supervisor_token = ControlToken::new("alpha-supervisor-test-credential".to_owned());
    let name: SupervisorName = "alpha".parse().unwrap();
    let task = TASK.parse().unwrap();
    let run = "run-20261111-193004-a1b2".parse().unwrap();
    let runs = [LiveRun {
        task: &task,
        run: &run,
        token: &run_token,
    }];
    let supervisors = [LiveSupervisor {
        name: &name,
        token: &supervisor_token,
    }];
    for mut request in requests().unwrap() {
        for requirement in [TokenRequirement::Required, TokenRequirement::Optional] {
            for client in [
                Client::Cli,
                Client::Dashboard {
                    login: "żaneta@example.com".parse().unwrap(),
                },
                Client::Run { task: task.clone() },
            ] {
                request.client = client;
                for token in [None, Some(owner.clone()), Some(run_token.clone()), Some(wrong.clone())] {
                    request.token = token;
                    assert_eq!(
                        authorize(&request, Listener::Supervisor, requirement, &owner, &runs, &supervisors),
                        Err(Refusal::NotASupervisor),
                        "{request:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_supervisor_token_is_refused_on_the_control_socket() {
    let owner = ControlToken::new("owner-test-credential".to_owned());
    let run_token = ControlToken::new("live-run-test-credential".to_owned());
    let supervisor_token = ControlToken::new("alpha-supervisor-test-credential".to_owned());
    let name: SupervisorName = "alpha".parse().unwrap();
    let task = TASK.parse().unwrap();
    let run = "run-20261111-193004-a1b2".parse().unwrap();
    let runs = [LiveRun {
        task: &task,
        run: &run,
        token: &run_token,
    }];
    let supervisors = [LiveSupervisor {
        name: &name,
        token: &supervisor_token,
    }];
    for mut request in requests().unwrap() {
        for requirement in [TokenRequirement::Required, TokenRequirement::Optional] {
            for client in [
                Client::Cli,
                Client::Dashboard {
                    login: "żaneta@example.com".parse().unwrap(),
                },
                Client::Run { task: task.clone() },
            ] {
                let human_client = !matches!(client, Client::Run { .. });
                request.client = client;
                request.token = Some(supervisor_token.clone());
                assert_eq!(
                    authorize(&request, Listener::Control, requirement, &owner, &runs, &supervisors),
                    Err(Refusal::SupervisorTokenOnControl { name: name.clone() }),
                    "{request:?}"
                );
                if human_client {
                    request.token = Some(owner.clone());
                    assert_eq!(
                        authorize(&request, Listener::Control, requirement, &owner, &runs, &supervisors),
                        Ok(Authority::Owner),
                        "{request:?}"
                    );
                }
            }
        }
    }
}

/// Every permission a supervisor can hold, in the order of the configuration's documentation.
const ALL_PERMISSIONS: [Permission; 12] = [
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
    Permission::Run,
];

/// What the supervisor policy says about one command, written out per command for the tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// Allowed to every supervisor, whatever its permissions.
    Always,
    /// Refused to every supervisor, whatever its permissions.
    Never,
    /// Allowed only to a supervisor whose permissions name this permission.
    Needs(Permission),
}

/// The supervisor policy of each command, one arm per variant.
fn rule_of(command: &Command) -> Rule {
    match command {
        Command::Status(_)
        | Command::Show(_)
        | Command::Subscribe(_)
        | Command::History(_)
        | Command::HistoryView(_)
        | Command::Vote { .. }
        | Command::Proposals => Rule::Always,
        Command::Gate(_)
        | Command::ResourceRun(_)
        | Command::RestartCheck
        | Command::DrainForRestart { .. }
        | Command::WorkerRequests(_)
        | Command::Unhold(_) => Rule::Never,
        Command::Room(request) => match request {
            agent_core::protocol::RoomRequest::Say { .. } | agent_core::protocol::RoomRequest::HostAction { .. } => {
                Rule::Never
            }
            agent_core::protocol::RoomRequest::Read { .. }
            | agent_core::protocol::RoomRequest::Post { .. }
            | agent_core::protocol::RoomRequest::Pass { .. }
            | agent_core::protocol::RoomRequest::CarriedPost { .. }
            | agent_core::protocol::RoomRequest::CarriedPass { .. }
            | agent_core::protocol::RoomRequest::PollTurn { .. }
            | agent_core::protocol::RoomRequest::StartTurn { .. } => Rule::Always,
        },
        Command::Run(_) => Rule::Needs(Permission::Run),
        Command::Answer(_) => Rule::Needs(Permission::Answer),
        Command::Stop(_) => Rule::Needs(Permission::Stop),
        Command::Pause(_) => Rule::Needs(Permission::Pause),
        Command::Unpause(_) => Rule::Needs(Permission::Unpause),
        Command::Resume(_) => Rule::Needs(Permission::Resume),
        Command::Renew(_) => Rule::Needs(Permission::Renew),
        Command::Say(_) => Rule::Needs(Permission::Say),
        Command::Remove(_) => Rule::Needs(Permission::Remove),
        Command::Swap(_) => Rule::Needs(Permission::Swap),
        Command::Add(_) => Rule::Needs(Permission::Add),
        Command::Accept(_) => Rule::Needs(Permission::Accept),
        Command::Notify(_) => Rule::Needs(Permission::Notify),
    }
}

/// The authority of the supervisor `name`, as `authorize` grants it on the supervisor socket.
fn supervisor_authority(name: &SupervisorName) -> Authority {
    Authority::Supervisor { name: name.clone() }
}

/// The first baseline request whose command has the given index.
fn request_of(index: usize) -> Result<Option<Request>, ProtocolError> {
    Ok(requests()?
        .into_iter()
        .find(|request| command_index(&request.command) == index))
}

#[test]
fn every_command_has_a_supervisor_decision() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let mut seen = BTreeSet::new();
    for request in requests().expect("the baseline requests parse") {
        seen.insert(command_index(&request.command));
        let rule = rule_of(&request.command);
        let without = permit_supervisor(supervisor_authority(&alpha), &request, &[]);
        let with_all = permit_supervisor(supervisor_authority(&alpha), &request, &ALL_PERMISSIONS);
        match rule {
            Rule::Always => {
                assert_eq!(without, Ok(supervisor_authority(&alpha)), "{request:?}");
                assert_eq!(with_all, Ok(supervisor_authority(&alpha)), "{request:?}");
            }
            Rule::Never => {
                assert!(
                    matches!(&with_all, Err(Refusal::NotPermitted { command, permission: None }) if *command == request.command.name()),
                    "{request:?}: {with_all:?}"
                );
            }
            Rule::Needs(permission) => {
                assert!(
                    matches!(&without, Err(Refusal::NotPermitted { command, permission: Some(p) }) if *p == permission && *command == request.command.name()),
                    "{request:?}: {without:?}"
                );
                assert_eq!(with_all, Ok(supervisor_authority(&alpha)), "{request:?}");
            }
        }
    }
    assert_eq!(seen, (0..18).collect());
}

#[test]
fn a_supervisor_without_answer_cannot_answer() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let mut permissions = ALL_PERMISSIONS.to_vec();
    permissions.retain(|permission| *permission != Permission::Answer);
    let request = request_of(3)
        .expect("the baseline parses")
        .expect("the baseline has an answer request");
    assert!(
        matches!(
            permit_supervisor(supervisor_authority(&alpha), &request, &permissions),
            Err(Refusal::NotPermitted {
                command: "answer",
                permission: Some(Permission::Answer),
            })
        ),
        "a supervisor whose permissions do not name answer is refused"
    );
}

#[test]
fn a_supervisor_can_always_read_the_status() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let request = request_of(1)
        .expect("the baseline parses")
        .expect("the baseline has a status request");
    assert_eq!(
        permit_supervisor(supervisor_authority(&alpha), &request, &[]),
        Ok(supervisor_authority(&alpha))
    );
}

#[test]
fn a_supervisor_can_never_ask_for_a_gate() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let request = request_of(10)
        .expect("the baseline parses")
        .expect("the baseline has a gate request");
    assert!(
        matches!(
            permit_supervisor(supervisor_authority(&alpha), &request, &ALL_PERMISSIONS),
            Err(Refusal::NotPermitted {
                command: "gate",
                permission: None
            })
        ),
        "no permission grants a gate to a supervisor"
    );
}

#[test]
fn permit_supervisor_leaves_the_authority_of_other_listeners_unchanged() {
    let gate = request_of(10)
        .expect("the baseline parses")
        .expect("the baseline has a gate request");
    let answer = request_of(3)
        .expect("the baseline parses")
        .expect("the baseline has an answer request");
    for authority in [Authority::Owner, Authority::Legacy] {
        assert_eq!(
            permit_supervisor(authority.clone(), &gate, &[]),
            Ok(authority.clone()),
            "a gate request of {authority:?} is not a supervisor's to refuse"
        );
        assert_eq!(
            permit_supervisor(authority.clone(), &answer, &[]),
            Ok(authority.clone()),
            "an answer of {authority:?} is not a supervisor's to refuse"
        );
    }
}

#[test]
fn a_refused_gate_says_that_no_supervisor_may_send_it() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let gate = request_of(10)
        .expect("the baseline parses")
        .expect("the baseline has a gate request");
    let refusal = permit_supervisor(supervisor_authority(&alpha), &gate, &ALL_PERMISSIONS)
        .expect_err("no permission grants a gate to a supervisor");
    assert_eq!(
        refusal.to_string(),
        "this supervisor may not send `gate`: no supervisor may send it, whatever its permissions"
    );
}
