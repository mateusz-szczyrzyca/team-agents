//! The stable spelling of a recorded outcome and the answer a command keeps when its audit fails.

use agent_core::ids::SupervisorName;
use agent_core::protocol::{Failure, FailureKind, Reply};
use tokio::sync::mpsc;

use super::{Action, Message, finish};

/// The task a stop action of these tests names.
const TASK: &str = "task-20261229-120000-aaaa";

/// A stop action of supervisor `alpha` on [`TASK`], as the socket builds it for a changing command.
fn action(supervisor: SupervisorName) -> Action {
    Action {
        supervisor,
        command: "stop",
        target: TASK.to_owned(),
    }
}

/// A refusal with the given kind and the message these tests carry through.
fn example_refusal(kind: FailureKind) -> Failure {
    Failure {
        kind,
        message: "example refusal".to_owned(),
    }
}

/// The answer of a command that reached no task, as the socket gives it back.
fn applied() -> Reply {
    Reply::Applied {
        tasks: Vec::new(),
        entry: None,
    }
}

/// Takes the room action of one audit and refuses to retain it, as an owner whose history write failed.
async fn refuse_retention(owner: &mut mpsc::Receiver<Message>) {
    let Some(Message::RecordAction { reply, .. }) = owner.recv().await else {
        panic!("the socket sent the fake owner no room action");
    };
    let retention = Failure {
        kind: FailureKind::Internal,
        message: "history unavailable".to_owned(),
    };
    assert!(
        matches!(reply.send(Err(retention)), Ok(())),
        "the socket still waits for the answer of the fake owner"
    );
}

#[test]
fn text_spells_every_failure_kind_in_its_stable_snake_case() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    for (kind, spelled) in [
        (FailureKind::Invalid, "invalid"),
        (FailureKind::NotFound, "not_found"),
        (FailureKind::Conflict, "conflict"),
        (FailureKind::Refused, "refused"),
        (FailureKind::Internal, "internal"),
    ] {
        let text = action(alpha.clone()).text(Some(&example_refusal(kind)));

        assert_eq!(
            text,
            format!("supervisor:alpha stop task-20261229-120000-aaaa: {spelled}: example refusal"),
            "kind {kind:?}"
        );
    }
}

#[test]
fn text_reports_acceptance_when_the_command_succeeded() {
    let alpha: SupervisorName = "alpha".parse().unwrap();

    let text = action(alpha).text(None);

    assert_eq!(text, "supervisor:alpha stop task-20261229-120000-aaaa: accepted");
}

#[tokio::test]
async fn finish_keeps_the_acceptance_when_the_owner_refuses_to_retain_it() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let (inbox, mut owner) = mpsc::channel::<Message>(4);

    let (outcome, ()) = tokio::join!(
        finish(&inbox, Some(action(alpha)), Ok(applied())),
        refuse_retention(&mut owner)
    );

    assert_eq!(
        outcome,
        Ok(applied()),
        "a failed audit must not turn an accepted command into a failure"
    );
}

#[tokio::test]
async fn finish_keeps_the_refusal_when_the_owner_refuses_to_retain_it() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let refusal = example_refusal(FailureKind::NotFound);
    let (inbox, mut owner) = mpsc::channel::<Message>(4);

    let (outcome, ()) = tokio::join!(
        finish::<Reply>(&inbox, Some(action(alpha)), Err(refusal.clone())),
        refuse_retention(&mut owner)
    );

    assert_eq!(
        outcome,
        Err(refusal),
        "a failed audit must not replace the refusal of the command"
    );
}

#[tokio::test]
async fn finish_keeps_the_acceptance_when_the_owner_inbox_is_closed() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let (inbox, owner) = mpsc::channel::<Message>(4);
    drop(owner);

    let outcome = finish(&inbox, Some(action(alpha)), Ok(applied())).await;

    assert_eq!(
        outcome,
        Ok(applied()),
        "a lost audit must not turn an accepted command into a failure"
    );
}

#[tokio::test]
async fn finish_keeps_the_refusal_when_the_owner_inbox_is_closed() {
    let alpha: SupervisorName = "alpha".parse().unwrap();
    let refusal = example_refusal(FailureKind::NotFound);
    let (inbox, owner) = mpsc::channel::<Message>(4);
    drop(owner);

    let outcome = finish::<Reply>(&inbox, Some(action(alpha)), Err(refusal.clone())).await;

    assert_eq!(
        outcome,
        Err(refusal),
        "a lost audit must not replace the refusal of the command"
    );
}
