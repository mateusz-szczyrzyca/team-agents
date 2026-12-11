//! Lifetime, failure and secrecy contracts of in-memory run registrations.

use super::*;
use agent_core::decide::control::{Authority, Refusal, TokenRequirement, authorize};
use agent_core::protocol::{Client, Command, GateRequest, Request, RequestId};

fn token() -> Result<ControlToken, TokenError> {
    Ok(ControlToken::new("ab".repeat(32)))
}

fn failed() -> Result<ControlToken, TokenError> {
    Err(TokenError::Generate {
        source: std::io::ErrorKind::PermissionDenied.into(),
    })
}

#[test]
fn a_lease_registers_authority_and_revokes_it_on_drop_but_keeps_redaction() {
    let secrets = RuntimeSecrets::default();
    let tokens = RunTokens::new(token, secrets.clone());
    let task: TaskId = "task-20261211-100000-task".parse().unwrap();
    let run: RunId = "run-20261211-100000-runa".parse().unwrap();
    let lease = tokens.issue(&task, &run).unwrap();
    assert_eq!(tokens.active().len(), 1);
    assert_eq!(lease.token(), &token().unwrap());
    assert_eq!(secrets.snapshot(), vec![token().unwrap()]);
    let mut request = Request::new(
        RequestId(1),
        Client::Run { task: task.clone() },
        Command::Gate(GateRequest { task: task.clone() }),
    );
    request.token = Some(lease.token().clone());
    let owner = ControlToken::new("cd".repeat(32));
    let active = tokens.active();
    let live: Vec<_> = active.iter().map(RunCredential::as_live).collect();
    assert_eq!(
        authorize(&request, TokenRequirement::Required, &owner, &live),
        Ok(Authority::Run { task, run })
    );
    drop(lease);
    assert_eq!(tokens.active().len(), 0);
    let active = tokens.active();
    let live: Vec<_> = active.iter().map(RunCredential::as_live).collect();
    assert_eq!(
        authorize(&request, TokenRequirement::Optional, &owner, &live),
        Err(Refusal::InvalidOwnerToken)
    );
    assert_eq!(secrets.snapshot(), vec![token().unwrap()]);
    let restarted = RunTokens::new(token, RuntimeSecrets::default());
    assert_eq!(restarted.active().len(), 0);
    assert_eq!(restarted.secrets().snapshot(), Vec::<ControlToken>::new());
    assert!(!format!("{tokens:?} {active:?} {secrets:?}").contains(token().unwrap().expose()));
}

#[test]
fn a_duplicate_run_cannot_replace_the_live_lease_and_entropy_errors_register_nothing() {
    let task: TaskId = "task-20261211-100000-task".parse().unwrap();
    let run: RunId = "run-20261211-100000-runa".parse().unwrap();
    let tokens = RunTokens::new(token, RuntimeSecrets::default());
    let lease = tokens.issue(&task, &run).unwrap();
    let error = tokens.issue(&task, &run).unwrap_err();
    assert!(matches!(error, TokenError::AlreadyLive { run: actual } if actual == run));
    assert_eq!(tokens.active().len(), 1);
    drop(lease);
    assert_eq!(tokens.active().len(), 0);
    let tokens = RunTokens::new(failed, RuntimeSecrets::default());
    let error = tokens.issue(&task, &run).unwrap_err();
    assert!(matches!(error, TokenError::Generate { source } if source.kind() == std::io::ErrorKind::PermissionDenied));
    assert_eq!(tokens.active().len(), 0);
    assert_eq!(tokens.secrets().snapshot(), Vec::<ControlToken>::new());
}

#[test]
fn runtime_secrets_ignore_empty_values_and_deduplicate_shared_registrations() {
    let secrets = RuntimeSecrets::default();
    secrets.register(&ControlToken::new(String::new()));
    assert_eq!(secrets.snapshot(), Vec::<ControlToken>::new());
    secrets.register(&token().unwrap());
    secrets.clone().register(&token().unwrap());
    assert_eq!(secrets.snapshot(), vec![token().unwrap()]);
}
