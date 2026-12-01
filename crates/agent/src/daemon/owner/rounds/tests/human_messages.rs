//! A message an agent sends to `human` on the bus is one notification: the daemon reads the bus log at every look, keeps
//! its cursor in the state and sends nothing that was written before it knew the cursor.

use std::io::Write as _;

use agent_core::ids::TeamId;
use agent_core::state::MergeMode;

use super::rig::{ONE, Rig, investigator, normal};

/// The fixture of a state written before the cursor of the messages for the human existed.
const STATE_BEFORE: &str = include_str!("../../../../../tests/fixtures/state-before-human-cursor.json");

/// A lead that sleeps and a member that sleeps, on the real bus.
async fn team_rig() -> Rig {
    Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await
}

/// Appends to the log of the bus the line the bus writes for a message `from` to `to` in `team`.
fn append(rig: &Rig, id: u64, from: &str, to: &str, team: &str, text: &str) {
    let line = serde_json::json!({
        "id": id,
        "ts": "2026-12-01 10:00:00",
        "from": from,
        "to": to,
        "team": team,
        "text": text,
    });
    let dir = rig.home.root().join("bus");
    std::fs::create_dir_all(&dir).unwrap();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("messages.jsonl"))
        .unwrap();
    writeln!(log, "{line}").unwrap();
}

/// The length of the log of the bus.
fn log_len(rig: &Rig) -> u64 {
    std::fs::metadata(rig.home.root().join("bus/messages.jsonl"))
        .unwrap()
        .len()
}

/// The notifications that carry a message of an agent.
fn messages(rig: &Rig) -> Vec<String> {
    rig.notifications()
        .into_iter()
        .filter(|text| text.contains("Message from"))
        .collect()
}

/// Waits until the daemon has looked at the bus log once: its state holds a cursor.
async fn first_look(rig: &Rig) {
    rig.state_where("the first look at the bus log", |state| {
        state.human_messages_cursor().is_some()
    })
    .await;
}

/// Starts the team of the tests and waits for the first look at the log.
async fn started(rig: &mut Rig) -> TeamId {
    rig.start().await;
    let (team, _) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    first_look(rig).await;
    team
}

#[tokio::test]
async fn a_message_of_a_member_to_the_human_is_one_notification_with_its_text() {
    let mut rig = team_rig().await;
    let team = started(&mut rig).await;

    append(&rig, 1, "claude-1", "claude-2", team.as_str(), "not for the human");
    append(&rig, 2, "claude-1", "human", team.as_str(), "Which branch is the base?");
    let text = rig.notification_with("Which branch is the base?").await;

    assert!(text.contains(&format!("Message from claude-1 ({team})")), "{text}");
    assert_eq!(messages(&rig).len(), 1, "{:?}", messages(&rig));
    rig.state_where("the cursor at the end of the log", |state| {
        state.human_messages_cursor() == Some(log_len(&rig))
    })
    .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_restart_of_the_daemon_does_not_send_a_message_again() {
    let mut rig = team_rig().await;
    let team = started(&mut rig).await;
    append(&rig, 1, "claude-1", "human", team.as_str(), "First question");
    rig.notification_with("First question").await;
    rig.state_where("the cursor at the end of the log", |state| {
        state.human_messages_cursor() == Some(log_len(&rig))
    })
    .await;
    rig.stop().await.unwrap();

    rig.start().await;
    append(&rig, 2, "claude-1", "human", team.as_str(), "Second question");
    rig.notification_with("Second question").await;

    let sent = messages(&rig);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent.iter().filter(|text| text.contains("First question")).count(), 1);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_message_in_the_log_of_a_state_before_the_cursor_is_not_sent() {
    let mut rig = team_rig().await;
    std::fs::write(rig.home.state_file(), STATE_BEFORE).unwrap();
    append(
        &rig,
        1,
        "claude-1",
        "human",
        "team-20261119-131420-8hbi",
        "Written before",
    );
    let before = log_len(&rig);

    rig.start().await;
    first_look(&rig).await;
    assert_eq!(rig.state().human_messages_cursor(), Some(before));
    append(
        &rig,
        2,
        "claude-1",
        "human",
        "team-20261119-131420-8hbi",
        "Written after",
    );
    rig.notification_with("Written after").await;

    let sent = messages(&rig);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(!sent[0].contains("Written before"), "{sent:?}");
    rig.stop().await.unwrap();
}
