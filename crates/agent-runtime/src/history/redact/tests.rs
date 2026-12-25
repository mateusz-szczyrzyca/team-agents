use super::*;

#[test]
fn github_access_read_token_is_redacted_in_literal_and_debug_escaped_history_text() {
    let secrets = Secrets::parse(r#"github_read_token = 'read-token-λ"line'"#, 0o600).unwrap();
    let redactor = Redactor::new(secrets);
    assert_eq!(redactor.text(r#"read-token-λ"line"#), "[REDACTED]");
    assert_eq!(redactor.text(r#"read-token-λ\"line"#), "[REDACTED]");
}

/// A history event record with a fixed team and time.
fn event_record(event: agent_core::history::HistoryEvent) -> Record {
    Record::Event(Box::new(agent_core::history::EventRecord {
        at: "2026-12-24T07:00:00Z".parse().unwrap(),
        team: "team-20261224-070000-k3x9".parse().unwrap(),
        rounds: Vec::new(),
        event,
    }))
}

/// Wraps a history event and asserts a configured credential in it is rejected.
fn assert_identity_rejected(secret: &str, event: agent_core::history::HistoryEvent) {
    let secrets = Secrets::parse(&format!("github_token = {secret:?}"), 0o600).unwrap();
    let redactor = Redactor::new(secrets);
    let mut record = event_record(event);
    assert!(
        !redactor.record(&mut record),
        "the credential in {secret} must reject the event"
    );
}

#[test]
fn answered_question_deciders_with_credentials_are_rejected() {
    use agent_core::decide::control::DecidedBy;
    use agent_core::history::HistoryEvent;
    use agent_core::ids::TaskId;
    use agent_core::state::AnsweredVia;
    use std::num::NonZeroU32;

    let asking: TaskId = "task-20261224-070001-a1b2".parse().unwrap();
    let deciding: TaskId = "task-20261224-070002-c3d4".parse().unwrap();

    assert_identity_rejected(
        "supervisor-secret",
        HistoryEvent::QuestionAnswered {
            task: asking.clone(),
            number: NonZeroU32::MIN,
            text: "## 1. Which?\n**Verdict:** ok".to_owned(),
            via: AnsweredVia::Command,
            by: Some(DecidedBy::Supervisor {
                name: "supervisor-secret".parse().unwrap(),
            }),
        },
    );
    assert_identity_rejected(
        deciding.as_str(),
        HistoryEvent::QuestionAnswered {
            task: asking,
            number: NonZeroU32::MIN,
            text: "## 1. Which?\n**Verdict:** ok".to_owned(),
            via: AnsweredVia::Command,
            by: Some(DecidedBy::Run { task: deciding.clone() }),
        },
    );
}

#[test]
fn controlled_deciders_with_credentials_are_rejected() {
    use agent_core::decide::control::DecidedBy;
    use agent_core::history::HistoryEvent;
    use agent_core::ids::TaskId;
    use agent_core::protocol::{Client, ControlAction, Target};

    let controlled: TaskId = "task-20261224-070001-a1b2".parse().unwrap();
    let deciding: TaskId = "task-20261224-070002-c3d4".parse().unwrap();

    assert_identity_rejected(
        "supervisor-secret",
        HistoryEvent::Controlled {
            action: ControlAction::Stop,
            target: Target::Task(controlled.clone()),
            by: Client::Cli,
            tasks: vec![controlled.clone()],
            decided_by: Some(DecidedBy::Supervisor {
                name: "supervisor-secret".parse().unwrap(),
            }),
        },
    );
    assert_identity_rejected(
        deciding.as_str(),
        HistoryEvent::Controlled {
            action: ControlAction::Stop,
            target: Target::Task(controlled.clone()),
            by: Client::Cli,
            tasks: vec![controlled],
            decided_by: Some(DecidedBy::Run { task: deciding.clone() }),
        },
    );
}

#[test]
fn stage_tokens_are_redacted_in_history_text() {
    let secrets = Secrets::parse("[stage_tokens]\ndeploy = 'stage-secret-7f3a'\n", 0o600).unwrap();
    let redactor = Redactor::new(secrets);

    assert_eq!(redactor.text("value stage-secret-7f3a"), "value [REDACTED]");
}
