//! A reviewer's next run is told the head its review was asked for, not the commit its worktree was left at (#1364).

use std::path::PathBuf;

use agent_core::ids::{TaskId, TeamId};
use agent_core::log::{LogEntry, LogEvent, LogLevel};
use agent_core::state::MergeMode;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, git, investigator, normal};

/// An approving final report.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// A reviewer that moves its worktree to the previous commit and holds until the daemon stops its run.
const MOVE_CLEAN_HOLD: &str = "set -eu\n\
    git switch --detach -q HEAD~1\n\
    : > .fake-moved\n\
    for _ in $(seq 1 3600); do sleep 0.05; done\n";

/// A reviewer that moves its worktree to the previous commit, leaves a tracked file changed and holds.
const MOVE_DIRTY_HOLD: &str = "set -eu\n\
    git switch --detach -q HEAD~1\n\
    printf 'dirty reviewer change\\n' >> README.md\n\
    : > .fake-moved\n\
    for _ in $(seq 1 3600); do sleep 0.05; done\n";

/// The rows of `event` in the daemon's log of `rig`, once the daemon has stopped.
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

/// A rig whose reviewer `inv-r1` runs `script` and then holds, with the older and asked commits of its review.
struct MovedReview {
    /// The daemon and its repository.
    rig: Rig,
    /// The team of the review.
    team: TeamId,
    /// The reviewer task of `inv-r1`.
    reviewer: TaskId,
    /// The reviewer's worktree.
    worktree: PathBuf,
    /// The commit the review was asked for.
    asked: String,
    /// The older commit the reviewer moved its worktree to.
    older: String,
}

/// Starts a review whose reviewer moves its worktree to `HEAD~1` and holds there, waiting for `.fake-moved`.
async fn start_moved_review(script: &str) -> MovedReview {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "script:move-and-hold,hold"),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("move-and-hold.sh"), script).unwrap();
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("the reviewers to be assigned", |state| {
            state
                .team(&team)
                .is_some_and(|team| team.reviewers().iter().any(|member| member.agent().name() == "inv-r1"))
        })
        .await;
    let reviewer = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|member| member.agent().name() == "inv-r1")
        .unwrap()
        .task()
        .clone();
    let worktree = rig.worktree(&reviewer);
    rig.wait_for("the reviewer's worktree to be moved", || {
        worktree.join(".fake-moved").is_file()
    })
    .await;
    let member = rig.worktree(&tasks[0]);
    let asked = git(&member, &["rev-parse", "HEAD"]);
    let older = git(&member, &["rev-parse", "HEAD~1"]);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), older);
    MovedReview {
        rig,
        team,
        reviewer,
        worktree,
        asked,
        older,
    }
}

#[tokio::test]
async fn a_resumed_review_is_told_the_asked_head_not_its_worktrees() {
    let mut moved = start_moved_review(MOVE_CLEAN_HOLD).await;
    moved.rig.stop().await.unwrap();
    moved.rig.start().await;
    let prompt = moved.rig.prompt(&moved.reviewer, 2).await;
    let head = git(&moved.worktree, &["rev-parse", "HEAD"]);
    moved.rig.stop().await.unwrap();

    assert_eq!(head, moved.asked, "the worktree is put back at the asked head");
    assert!(
        prompt.contains(&format!("Its head is the commit `{}`", moved.asked)),
        "{prompt}"
    );
    assert!(prompt.contains("## Harness gate at the reviewed commit"), "{prompt}");
    assert!(prompt.contains(&format!("Commit: `{}`", moved.asked)), "{prompt}");
}

#[tokio::test]
async fn a_moved_clean_reviewer_worktree_is_put_back_at_the_asked_head() {
    let mut moved = start_moved_review(MOVE_CLEAN_HOLD).await;
    moved.rig.stop().await.unwrap();
    moved.rig.start().await;
    let prompt = moved.rig.prompt(&moved.reviewer, 2).await;
    let head = git(&moved.worktree, &["rev-parse", "HEAD"]);
    moved.rig.stop().await.unwrap();

    assert_eq!(head, moved.asked);
    assert!(prompt.contains(&moved.asked), "{prompt}");
    let switched: Vec<_> = rows(&moved.rig, LogEvent::WorktreeSwitched)
        .into_iter()
        .filter(|row| row.task() == Some(&moved.reviewer))
        .collect();
    assert_eq!(switched.len(), 1, "{switched:#?}");
    assert_eq!(switched[0].level(), LogLevel::Info);
    assert_eq!(switched[0].team(), Some(&moved.team));
    assert_eq!(field(&switched[0], "from"), moved.older);
    assert_eq!(field(&switched[0], "to"), moved.asked);
}

#[tokio::test]
async fn a_reviewer_worktree_with_changes_is_left_and_told_the_asked_head() {
    let mut moved = start_moved_review(MOVE_DIRTY_HOLD).await;
    moved.rig.stop().await.unwrap();
    moved.rig.start().await;
    let prompt = moved.rig.prompt(&moved.reviewer, 2).await;
    let head = git(&moved.worktree, &["rev-parse", "HEAD"]);
    let readme = std::fs::read_to_string(moved.worktree.join("README.md")).unwrap();
    moved.rig.stop().await.unwrap();

    assert_eq!(head, moved.older, "the worktree with changes is left where it is");
    assert_eq!(readme, "Hello\ndirty reviewer change\n");
    assert!(
        prompt.contains(&format!("Its head is the commit `{}`", moved.asked)),
        "{prompt}"
    );
    assert!(prompt.contains("## Harness gate at the reviewed commit"), "{prompt}");
    assert!(prompt.contains(&format!("Commit: `{}`", moved.asked)), "{prompt}");
    assert_eq!(rows(&moved.rig, LogEvent::WorktreeSwitched), []);
}
