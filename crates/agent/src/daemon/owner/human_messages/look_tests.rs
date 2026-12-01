//! The look at the bus log for the messages to the human, on an owner that is not running: a look is one call, so what
//! the notifier refuses, what the log does and what the state keeps between two looks are exact.

use std::io::Write as _;
use std::path::PathBuf;

use time::Duration;

use super::super::fixture::{Daemon, pair_state};
use crate::fixtures::team_id;

/// The messages the notifier takes in one second of the clock of the tests.
const PER_SECOND: u64 = 100;

/// The log of the bus of the home of `daemon`.
fn log_of(daemon: &Daemon) -> PathBuf {
    daemon.home.root().join("bus/messages.jsonl")
}

/// Appends to the log the line the bus writes for a message `from` to `to`: no `team` key, as the bus writes none for
/// a message to the human. Returns the length of the log after it.
fn append(daemon: &Daemon, from: &str, to: &str, text: &str) -> u64 {
    let line = serde_json::json!({
        "id": 1,
        "ts": "2026-12-01 10:00:00",
        "from": from,
        "to": to,
        "kind": "chat",
        "data": {"body": text},
        "text": text,
    });
    let path = log_of(daemon);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(log, "{line}").unwrap();
    std::fs::metadata(&path).unwrap().len()
}

/// The state of a team with its cursor of the messages for the human at `cursor`.
fn state_with_cursor(cursor: u64) -> agent_core::state::State {
    let mut state = pair_state();
    state.set_human_messages_cursor(cursor);
    state
}

#[tokio::test]
async fn a_message_the_notifier_refuses_is_sent_at_the_next_look_and_the_ones_before_it_are_not_sent_again() {
    let daemon = Daemon::new(&state_with_cursor(0), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut ends = Vec::new();
    for number in 1..=PER_SECOND + 1 {
        ends.push(append(&daemon, "claude-1", "human", &format!("question-{number:03}")));
    }

    owner.tell_human_messages().await.unwrap();

    assert_eq!(daemon.notifications().len(), 100);
    assert_eq!(
        daemon.state().human_messages_cursor(),
        ends.get(99).copied(),
        "the cursor stops after the last message that was sent"
    );
    daemon.clock.advance(Duration::seconds(1));
    owner.tell_human_messages().await.unwrap();
    let sent = daemon.notifications();
    assert_eq!(sent.len(), 101);
    assert_eq!(sent.iter().filter(|text| text.contains("question-101")).count(), 1);
    assert_eq!(daemon.state().human_messages_cursor(), ends.last().copied());
}

#[tokio::test]
async fn a_log_shorter_than_the_saved_cursor_moves_the_saved_cursor_back_with_no_message_to_send() {
    let daemon = Daemon::new(&state_with_cursor(1000), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let end = append(&daemon, "claude-1", "claude-2", "for an agent");

    owner.tell_human_messages().await.unwrap();

    assert_eq!(daemon.state().human_messages_cursor(), Some(end));
}

#[tokio::test]
async fn an_unreadable_log_keeps_the_cursor_and_the_message_is_sent_once_the_log_is_repaired() {
    let daemon = Daemon::new(&state_with_cursor(0), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    // A directory opens and cannot be read: the log is there and unreadable.
    std::fs::create_dir_all(log_of(&daemon)).unwrap();

    owner.tell_human_messages().await.unwrap();

    assert_eq!(daemon.state().human_messages_cursor(), Some(0));
    assert_eq!(daemon.notifications(), Vec::<String>::new());
    std::fs::remove_dir(log_of(&daemon)).unwrap();
    let end = append(&daemon, "claude-1", "human", "Which branch is the base?");
    owner.tell_human_messages().await.unwrap();
    let sent = daemon.notifications();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent.first().unwrap().contains("Which branch is the base?"));
    assert_eq!(daemon.state().human_messages_cursor(), Some(end));
}

#[tokio::test]
async fn a_message_the_bus_wrote_without_a_team_names_the_open_team_of_its_sender() {
    let daemon = Daemon::new(&state_with_cursor(0), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    append(&daemon, "claude-2", "human", "The gate fails");

    owner.tell_human_messages().await.unwrap();

    let sent = daemon.notifications();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let expected = format!("Message from claude-2 ({})\nThe gate fails", team_id(0));
    assert_eq!(sent.first().map(|text| text.trim_end()), Some(expected.as_str()));
}
