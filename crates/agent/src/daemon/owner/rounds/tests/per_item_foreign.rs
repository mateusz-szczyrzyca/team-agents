//! A `PerItem` branch carrying commits from another item or a merge of anything other than `origin/<base>` is not
//! pushed: the holder is sent back with `AutopilotPrompt::ForeignCommits`, `publish_foreign_commits` is logged, and
//! three refusals in a row hold the task for the human. An `Integration` team bypasses the check.

use std::collections::BTreeSet;
use std::process::Command;

use agent_core::ids::TeamId;
use agent_core::log::{LogEntry, LogEvent};
use agent_core::state::{ItemPhase, MergeMode, State};
use agent_runtime::history::Reader;

use super::rig::{PARALLEL, Rig, investigator, normal};

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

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

/// The pull request branch of item `id` of `team` in `state`, once it is in review or approved.
fn review_branch(state: &State, team: &TeamId, id: &str) -> String {
    let progress = state.team(team).unwrap().item(id.parse().unwrap()).unwrap();
    let (ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. }) = progress.phase() else {
        panic!("item {id} is not in review or approved: {:?}", progress.phase())
    };
    pr.branch.to_string()
}

/// Provokes the `PublishForeignCommits` event for the exhaustive `daemon_log` coverage test.
pub(in crate::daemon::owner) async fn record_publish_foreign_commits(observed: &mut BTreeSet<LogEvent>) {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "merge-other-work,rebuild-clean"),
            normal("claude-2", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}publication = \"per-item\"\n")).unwrap();
    rig.start().await;

    let (team, _tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    rig.state_where("both items in review after clean rebuild", |state| {
        state.team(&team).is_some_and(|team| {
            ["1.1", "2.1"].iter().all(|id| {
                team.item(id.parse().unwrap())
                    .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { .. } | ItemPhase::Approved { .. }))
            })
        })
    })
    .await;
    rig.stop().await.unwrap();

    let found = rows(&rig, LogEvent::PublishForeignCommits);
    assert!(!found.is_empty(), "PublishForeignCommits event was not produced");
    assert_eq!(found[0].level(), LogEvent::PublishForeignCommits.level());
    observed.insert(LogEvent::PublishForeignCommits);
}

// Rule: a PerItem branch that merges another item's branch is not pushed; the holder gets ForeignCommits naming the
// other item's commits, publish_foreign_commits is logged, and rebuilding cleanly opens 1.1's PR with only m1's commit.
#[tokio::test]
async fn per_item_branch_with_foreign_commits_is_refused_until_rebuilt_cleanly() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "merge-other-work,rebuild-clean"),
            normal("claude-2", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}publication = \"per-item\"\n")).unwrap();
    rig.start().await;

    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    let state = rig
        .state_where("both items in review after clean rebuild", |state| {
            state.team(&team).is_some_and(|team| {
                ["1.1", "2.1"].iter().all(|id| {
                    team.item(id.parse().unwrap()).is_some_and(|item| {
                        matches!(item.phase(), ItemPhase::InReview { .. } | ItemPhase::Approved { .. })
                    })
                })
            })
        })
        .await;
    rig.stop().await.unwrap();

    // m1 (tasks[1]) was sent back once with ForeignCommits naming m2's commit.
    let prompt2 = std::fs::read_to_string(rig.worktree(&tasks[1]).join(".fake-prompt-2"))
        .expect("m1 must have been sent back for a second run");
    assert!(
        prompt2.contains("FOREIGN COMMITS"),
        "expected ForeignCommits prompt, got:\n{prompt2}"
    );
    assert!(
        prompt2.contains("Work of run 1 of claude-2"),
        "expected ForeignCommits prompt to name m2's commit, got:\n{prompt2}"
    );

    // publish_foreign_commits was logged with team, item and counts.
    let logged = rows(&rig, LogEvent::PublishForeignCommits);
    assert_eq!(logged.len(), 1, "{logged:#?}");
    assert_eq!(logged[0].level(), LogEvent::PublishForeignCommits.level());
    assert_eq!(
        logged[0].fields().get("from_items").and_then(serde_json::Value::as_u64),
        Some(1)
    );
    assert_eq!(
        logged[0].fields().get("merges").and_then(serde_json::Value::as_u64),
        Some(1)
    );

    // After m1 rebuilt cleanly, 1.1's PR carries only m1's single clean commit.
    let branch_1_1 = review_branch(&state, &team, "1.1");
    let count_out = Command::new("git")
        .args(["rev-list", "--count", &format!("origin/main..origin/{branch_1_1}")])
        .current_dir(rig.worktree(&tasks[1]))
        .output()
        .unwrap();
    assert!(count_out.status.success());
    let commit_count = String::from_utf8(count_out.stdout).unwrap();
    assert_eq!(commit_count.trim(), "1", "1.1 PR must carry only m1's clean commit");
}

// Rule: three foreign-commit refusals in a row hold the task for the human, like GATE_SEND_BACKS.
#[tokio::test]
async fn three_foreign_commit_refusals_in_a_row_hold_the_task_for_the_human() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "merge-other-work,re-gate-done,re-gate-done,re-gate-done"),
            normal("claude-2", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}publication = \"per-item\"\n")).unwrap();
    rig.start().await;

    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    let m1_task = tasks[1].clone();
    let state = rig
        .state_where("m1 held for human after 3 refusals", |state| {
            state.escalations().is_held(&m1_task)
        })
        .await;
    rig.stop().await.unwrap();

    // 1.1 must still be InProgress (no PR opened for 1.1).
    let item_1_1 = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
    assert!(
        matches!(item_1_1.phase(), ItemPhase::InProgress { .. }),
        "1.1 must not be published: {:?}",
        item_1_1.phase()
    );
    let logged = rows(&rig, LogEvent::PublishForeignCommits);
    assert!(
        !logged.is_empty(),
        "expected publish_foreign_commits log entries before holding for human"
    );
}

// Rule: an Integration team never runs the foreign-commit check and publishes as today.
#[tokio::test]
async fn integration_team_publishes_merged_item_branch_without_foreign_refusal() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "integrate"),
            normal("claude-1", "merge-other-work"),
            normal("claude-2", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;

    let (team, _tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    rig.state_where("both items in review on integration team", |state| {
        state.team(&team).is_some_and(|team| {
            ["1.1", "2.1"].iter().all(|id| {
                team.item(id.parse().unwrap())
                    .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { .. } | ItemPhase::Approved { .. }))
            })
        })
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(rows(&rig, LogEvent::PublishForeignCommits), []);
}
