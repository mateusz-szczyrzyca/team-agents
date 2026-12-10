//! The next item of a member starts in its worktree even when the run before left a finished revert in it: the daemon clears
//! the revert and logs it. A revert with changes is not cleared: the next item waits, and the refusal is logged once.

use std::time::Duration;

use agent_core::log::{LogEntry, LogEvent, LogLevel};
use agent_core::state::MergeMode;
use agent_runtime::history::Reader;

use super::rig::{CHAIN, Rig, git, investigator, normal};

/// The first run of the member: commits its item, then makes a revert of two commits stop at a conflict on the first one.
/// The conflict is resolved and committed, so git keeps only the sequencer state, as after a finished revert.
const LEAVE_A_FINISHED_REVERT: &str = r#"set -eu
export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com
commit() { git -c commit.gpgsign=false commit -q "$@"; }
exclude="$(git rev-parse --git-path info/exclude)"
mkdir -p "$(dirname "$exclude")"
echo '.fake-*' >> "$exclude"
echo item > work-1.txt
git add work-1.txt
commit -m 'Work of the item'
for value in one two three four; do
  echo "$value" > a.txt
  git add a.txt
  commit -m "Change to $value"
done
git -c commit.gpgsign=false revert --no-edit HEAD~1 HEAD~2 || true
echo resolved > a.txt
git add a.txt
commit --no-edit
"#;

/// The first run of the member as [`LEAVE_A_FINISHED_REVERT`], but the conflict is left open: the revert is under way with
/// changes in the tree.
const LEAVE_AN_UNFINISHED_REVERT: &str = r#"set -eu
export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com
commit() { git -c commit.gpgsign=false commit -q "$@"; }
echo item > work-1.txt
git add work-1.txt
commit -m 'Work of the item'
for value in one two three four; do
  echo "$value" > a.txt
  git add a.txt
  commit -m "Change to $value"
done
git -c commit.gpgsign=false revert --no-edit HEAD~1 HEAD~2 || true
"#;

/// A rig whose member runs `scenario`, with the first run's script written as `script`, and two reviewers that approve.
async fn rig_running(scenario: &'static str, script: &str) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", scenario),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        false,
    )
    .await;
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("leave.sh"), script).unwrap();
    rig
}

/// The rows of the daemon's log with the event `event`.
fn rows(rig: &Rig, event: LogEvent) -> Vec<LogEntry> {
    Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == event)
        .collect()
}

/// The text of the field `name` of `entry`.
fn field<'a>(entry: &'a LogEntry, name: &str) -> &'a str {
    entry
        .fields()
        .get(name)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("no text field {name}: {entry:?}"))
}

// Rule: a worktree left with a finished revert is cleared before the member's next item starts: the next item is started in
// the worktree, and the clearing is logged once with the operation it cleared.
#[tokio::test]
async fn a_finished_revert_left_by_a_run_is_cleared_before_the_next_item_starts() {
    let mut rig = rig_running("script:leave,work", LEAVE_A_FINISHED_REVERT).await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::Autopilot, None).await;
    let next = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    assert!(!next.is_empty(), "the next item was not started");
    let cleared = rows(&rig, LogEvent::WorktreeSwitched);
    assert_eq!(cleared.len(), 1, "{cleared:#?}");
    assert_eq!(cleared[0].level(), LogLevel::Info);
    assert_eq!(cleared[0].task(), Some(&tasks[0]));
    assert_eq!(field(&cleared[0], "item"), "1.2");
    assert_eq!(field(&cleared[0], "cleared"), "revert");
    assert_eq!(rows(&rig, LogEvent::WorktreeSwitchRefused), []);
}

// Rule: a revert with changes is not cleared and not switched away from: the next item waits, its worktree is left as it
// was, and the refusal is logged once however many looks of the daemon find it.
#[tokio::test]
async fn an_unfinished_revert_with_changes_keeps_the_next_item_waiting_and_is_warned_once() {
    let mut rig = rig_running("script:leave,work", LEAVE_AN_UNFINISHED_REVERT).await;
    rig.start_with_tick(Duration::from_millis(10)).await;
    let (_, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::Autopilot, None).await;
    let worktree = rig.worktree(&tasks[0]);
    rig.wait_for("the refusal of the next item", || {
        rows(&rig, LogEvent::WorktreeSwitchRefused).len() == 1
    })
    .await;
    // Looks go on every tick of 10 ms: this gives the daemon many more looks at the waiting item.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let status = git(&worktree, &["status", "--porcelain"]);
    let refused = rows(&rig, LogEvent::WorktreeSwitchRefused);
    let switched = rows(&rig, LogEvent::WorktreeSwitched);
    rig.stop().await.unwrap();

    assert!(
        status.contains("a.txt"),
        "the tree with the open conflict was touched: {status}"
    );
    assert_eq!(switched, []);
    assert_eq!(refused.len(), 1, "{refused:#?}");
    assert_eq!(refused[0].count().get(), 1, "{refused:#?}");
    assert_eq!(refused[0].level(), LogLevel::Warn);
    assert_eq!(refused[0].task(), Some(&tasks[0]));
    assert_eq!(field(&refused[0], "item"), "1.2");
    assert_eq!(field(&refused[0], "kept"), "revert");
}
