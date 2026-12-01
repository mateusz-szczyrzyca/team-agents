//! A solo task that ends with `SPLIT: <item>` is refused in the open: one log record and one notification to the human
//! for each task and item, since a solo task has no bus team to be answered on.

use agent_core::log::{LogEntry, LogEvent};
use agent_core::state::MergeMode;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, investigator, normal};

/// A rig with the solo agent `claude-1` running `script` and two reviewers that approve.
async fn solo_rig(script: &'static str) -> Rig {
    Rig::new(
        &[
            normal("claude-1", script),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        false,
    )
    .await
}

/// The records of the daemon's log of the event `event`.
fn records(rig: &Rig, event: LogEvent) -> Vec<LogEntry> {
    Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event() == event)
        .collect()
}

/// The notifications to the human about a split a solo task proposed.
fn told(rig: &Rig) -> Vec<String> {
    rig.notifications()
        .into_iter()
        .filter(|text| text.contains("A solo task proposed a split"))
        .collect()
}

#[tokio::test]
async fn a_solo_task_that_ends_with_split_is_refused_with_one_record_and_one_notification() {
    let mut rig = solo_rig("done:SPLIT: 1.1").await;
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let text = rig.notification_with("A solo task proposed a split").await;
    rig.stop().await.unwrap();

    assert!(text.contains(tasks[0].as_str()), "{text}");
    assert!(text.contains("item 1.1"), "{text}");
    let found = records(&rig, LogEvent::SplitRefusedSolo);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].task(), Some(&tasks[0]));
    assert_eq!(
        serde_json::Value::Object(found[0].fields().clone().into_iter().collect()),
        serde_json::json!({"item": "1.1"})
    );
}

/// What the notification of the round says when its pull request cannot be published: the solo task was sent back
/// until the harness gave it up, so the task ended several runs.
const GIVEN_UP: &str = "could not be published";

#[tokio::test]
async fn a_solo_task_that_ends_with_split_in_every_run_is_told_to_the_human_only_once() {
    let mut rig = solo_rig("done:SPLIT: 1.1").await;
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.notification_with(GIVEN_UP).await;
    rig.stop().await.unwrap();

    assert_eq!(told(&rig).len(), 1, "{:?}", rig.notifications());
    let found = records(&rig, LogEvent::SplitRefusedSolo);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].task(), Some(&tasks[0]));
}

#[tokio::test]
async fn a_solo_task_that_ends_without_split_is_told_nothing_new() {
    let mut rig = solo_rig("done:The item is done.").await;
    rig.start().await;
    let (_team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.notification_with(GIVEN_UP).await;
    rig.stop().await.unwrap();

    assert_eq!(told(&rig), Vec::<String>::new());
    assert_eq!(records(&rig, LogEvent::SplitRefusedSolo), Vec::new());
}

/// Runs a solo task that ends with `SPLIT: 1.1`, checks the record of the refusal and records the event in `observed`
/// for the log-coverage tests.
pub(super) async fn record_split_refused_solo(observed: &mut std::collections::BTreeSet<LogEvent>) {
    let mut rig = solo_rig("done:SPLIT: 1.1").await;
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("A solo task proposed a split").await;
    rig.stop().await.unwrap();
    let found = records(&rig, LogEvent::SplitRefusedSolo);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].level(), LogEvent::SplitRefusedSolo.level());
    assert_eq!(found[0].task(), Some(&tasks[0]));
    observed.insert(LogEvent::SplitRefusedSolo);
}

#[tokio::test]
async fn a_restart_of_the_daemon_does_not_tell_the_human_again_of_a_solo_split() {
    let mut rig = solo_rig("done:SPLIT: 1.1").await;
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("A solo task proposed a split").await;
    rig.stop().await.unwrap();

    rig.start().await;
    rig.notification_with(GIVEN_UP).await;
    rig.stop().await.unwrap();

    assert_eq!(told(&rig).len(), 1, "{:?}", rig.notifications());
    let found = records(&rig, LogEvent::SplitRefusedSolo);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].task(), Some(&tasks[0]));
}
