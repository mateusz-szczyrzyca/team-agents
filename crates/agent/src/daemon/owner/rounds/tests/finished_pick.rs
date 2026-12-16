//! The next item of a member starts in its worktree even when the run before left a finished revert in it: the daemon clears
//! the revert and logs it. A revert with changes is not cleared: the next item waits, and the refusal is logged once.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_core::log::{LogEntry, LogEvent, LogLevel};
use agent_core::state::MergeMode;
use agent_runtime::history::Reader;

use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Problem, Reporter, Setup, Started};

use super::rig::{CHAIN, Rig, git, investigator, normal};

use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{repo, solo_state, task, team_id};

use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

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
    assert_eq!(refused[0].level(), LogLevel::Warn);
    assert_eq!(refused[0].task(), Some(&tasks[0]));
    assert_eq!(field(&refused[0], "item"), "1.2");
    assert_eq!(field(&refused[0], "kept"), "revert");
}

/// Reports nothing: the warnings of these tests are read from the history, not from the reporter.
#[derive(Debug)]
struct SilentReporter;

impl Reporter for SilentReporter {
    fn report(&self, _problem: &Problem) {}
}

/// Makes the worktree of task 1 of `daemon` a repository on a branch `main` and runs `script` in it, which leaves its state.
fn leave_in_worktree(daemon: &Daemon, script: &str) -> PathBuf {
    let worktree = daemon.home.worktree_dir(&repo(), &task(1));
    crate::recorded_worktree::create(&daemon.home, &worktree, "fixture\n");
    daemon.attach_origin(&worktree);
    run_script(&worktree, script);
    worktree
}

/// Runs `script` with `sh` in `dir`, as the run of a member would, and fails the test when it does not succeed.
fn run_script(dir: &Path, script: &str) {
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(status.success(), "the script failed in {dir:?}");
}

/// Writes the daemon's log at `level` and above from its looks to a history at `path`. The caller closes the writer of the returned history
/// before it reads the file.
fn log_warnings(daemon: &Daemon, path: &Path, level: LogLevel) -> (Started, tracing::Dispatch) {
    let db = HistoryDb::open(path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        level,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    (started, dispatch)
}

/// The rows of the daemon's log in the history at `path` with the event `event`.
fn logged(path: &Path, event: LogEvent) -> Vec<LogEntry> {
    Reader::open(path)
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == event)
        .collect()
}

/// Commits the conflict left open by [`LEAVE_AN_UNFINISHED_REVERT`], which finishes the revert.
const FINISH_THE_REVERT: &str = r"set -eu
export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com
echo resolved > a.txt
git add a.txt
git -c commit.gpgsign=false commit -q --no-edit
";

// Rule: a refusal is warned once per task, item and cause, however many looks of the owner find the item still waiting.
// The looks are driven one by one, so the three looks happen before the assertion, not after a wait.
#[tokio::test]
async fn an_unfinished_revert_is_warned_once_however_many_looks_find_it() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worktree = leave_in_worktree(&daemon, LEAVE_AN_UNFINISHED_REVERT);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let (started, dispatch) = log_warnings(&daemon, &path, LogLevel::Warn);

    async {
        for _ in 0..3 {
            daemon.clock.advance(time::Duration::seconds(1));
            owner.look_at(&team_id(0));
            owner.team_life().await.unwrap();
        }
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let refused = logged(&path, LogEvent::WorktreeSwitchRefused);
    assert_eq!(refused.len(), 1, "{refused:#?}");
    assert_eq!(
        refused[0].count().get(),
        1,
        "three looks warned more than once: {refused:#?}"
    );
    assert_eq!(refused[0].level(), LogLevel::Warn);
    assert_eq!(refused[0].task(), Some(&task(1)));
    assert!(git(&worktree, &["status", "--porcelain"]).contains("a.txt"));
}

// Rule: when the task's worktree is switched to its item, the refusals warned for the task are forgotten, so a later
// refusal of the task is warned again.
#[tokio::test]
async fn a_switch_that_goes_through_forgets_the_refusals_warned_for_its_task() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worktree = leave_in_worktree(&daemon, LEAVE_AN_UNFINISHED_REVERT);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let (started, dispatch) = log_warnings(&daemon, &path, LogLevel::Info);

    let refuse = async {
        daemon.clock.advance(time::Duration::seconds(1));
        owner.look_at(&team_id(0));
        owner.team_life().await.unwrap();
    }
    .with_subscriber(dispatch.clone());
    refuse.await;
    assert!(
        owner.switch_warnings.iter().any(|(warned, _, _)| *warned == task(1)),
        "the refusal is not remembered: {:?}",
        owner.switch_warnings
    );

    run_script(&worktree, FINISH_THE_REVERT);
    let switch = async {
        daemon.clock.advance(time::Duration::seconds(1));
        owner.look_at(&team_id(0));
        owner.team_life().await.unwrap();
    }
    .with_subscriber(dispatch);
    switch.await;

    started.writer.close().unwrap();
    assert!(
        !owner.switch_warnings.iter().any(|(warned, _, _)| *warned == task(1)),
        "a switch that went through kept the refusals of its task: {:?}",
        owner.switch_warnings
    );
    let cleared = logged(&path, LogEvent::WorktreeSwitched);
    assert_eq!(cleared.len(), 1, "{cleared:#?}");
    assert_eq!(field(&cleared[0], "cleared"), "revert");
}

/// The first run of the member: commits its item, then creates the branch of item 1.2 with a commit and switches back,
/// leaving that branch kept in the worktree as from an earlier assignment.
const LEAVE_THE_NEXT_BRANCH: &str = r#"set -eu
export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com
commit() { git -c commit.gpgsign=false commit -q "$@"; }
exclude="$(git rev-parse --git-path info/exclude)"
mkdir -p "$(dirname "$exclude")"
echo '.fake-*' >> "$exclude"
echo item > work-1.txt
git add work-1.txt
commit -m 'Work of the item'
cur="$(git rev-parse --abbrev-ref HEAD)"
next="${cur%-1.1}-1.2"
git switch -q -c "$next"
echo kept > kept.txt
git add kept.txt
commit -m 'Kept work'
git switch -q "$cur"
"#;

// Rule: when the branch of a member's next item already exists in its worktree, the daemon switches to it and keeps
// its commits instead of failing with `already exists`.
#[tokio::test]
async fn the_branch_an_item_kept_in_the_worktree_is_switched_to_with_its_commits() {
    let mut rig = rig_running("script:leave,work", LEAVE_THE_NEXT_BRANCH).await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::Autopilot, None).await;
    let next = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    assert!(!next.is_empty(), "the next item was not started");
    let failed = rows(&rig, LogEvent::GitCallFailed);
    assert!(
        !failed
            .iter()
            .any(|row| row.fields().get("item").and_then(serde_json::Value::as_str) == Some("1.2")),
        "unexpected GitCallFailed for item 1.2: {failed:#?}"
    );
    let switched = rows(&rig, LogEvent::WorktreeSwitched);
    assert_eq!(switched.len(), 1, "{switched:#?}");
    assert_eq!(switched[0].level(), LogLevel::Info);
    assert_eq!(switched[0].task(), Some(&tasks[0]));
    assert_eq!(field(&switched[0], "item"), "1.2");
    assert_eq!(field(&switched[0], "kept"), "branch");
    let branch = agent_core::decide::assign::dispatch::item_branch_name(
        &"claude-1".parse().unwrap(),
        &tasks[0],
        "1.2".parse().unwrap(),
    );
    let log = git(&rig.worktree(&tasks[0]), &["log", "--format=%s", &branch]);
    assert!(log.contains("Kept work"), "kept commit missing from {branch}:\n{log}");
}
