//! How the daemon's answer action entries are read.

use agent_core::state::{RoomAuthor, RoomEntry, RoomKind};

use super::{AnswerAction, answer_action};

/// An entry of `kind` with `text`, as the daemon records an action.
fn entry(kind: RoomKind, text: &str) -> RoomEntry {
    RoomEntry {
        id: "M-4".parse().unwrap(),
        at: "2026-12-30T11:27:49Z".parse().unwrap(),
        from: RoomAuthor::Daemon,
        kind,
        text: text.to_owned().try_into().unwrap(),
        to: None,
        reply_to: None,
    }
}

#[test]
fn an_accepted_answer_action_names_the_supervisor_task_and_number() {
    let entry = entry(
        RoomKind::Action,
        "supervisor:pilot answer task-20261230-102058-xqxo questions-1: accepted",
    );

    assert_eq!(
        answer_action(&entry),
        Some(AnswerAction {
            supervisor: "pilot".parse().unwrap(),
            task: "task-20261230-102058-xqxo",
            number: 1.try_into().unwrap(),
            outcome: "accepted",
        })
    );
}

#[test]
fn a_refused_answer_action_gives_the_kind_of_its_refusal() {
    let entry = entry(
        RoomKind::Action,
        "supervisor:pilot answer task-20261230-102058-xqxo questions-2: refused: the task is not waiting",
    );

    assert_eq!(answer_action(&entry).map(|action| action.outcome), Some("refused"));
}

#[test]
fn other_actions_and_messages_are_not_answers() {
    for (kind, text) in [
        (RoomKind::Action, "supervisor:pilot room post: accepted"),
        (RoomKind::Action, "supervisor:pilot answer task-1 checks-1: accepted"),
        (
            RoomKind::Message,
            "supervisor:pilot answer task-20261230-102058-xqxo questions-1: accepted",
        ),
    ] {
        assert_eq!(answer_action(&entry(kind, text)), None, "{text}");
    }
}
