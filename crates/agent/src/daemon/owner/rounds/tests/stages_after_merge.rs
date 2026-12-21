//! Stage checks that run after a pull request is merged, and what a failure tells the human.

use agent_core::config::StageName;
use agent_core::ids::{TaskId, TeamId};
use agent_core::state::{Completion, ItemPhase, MergeMode, RoundEnd, StageCheckOutcome, StageCheckRecord};

use super::rig::{ONE, Rig, investigator, normal};

fn stages(rig: &Rig, task: &TaskId) -> Option<Vec<StageCheckRecord>> {
    let text = std::fs::read_to_string(rig.home.stages_file(task)).ok()?;
    serde_json::from_str(&text).ok()
}

async fn team_with_rules(rules: &str) -> (Rig, TeamId, TaskId) {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    rig.write_rules(rules);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    (rig, team, tasks[0].clone())
}

#[tokio::test]
async fn a_check_after_the_merge_runs_on_the_merge_commit_and_its_pass_tells_nothing() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    let evidence = rig.home.root().join("stage-head");
    rig.write_rules(&format!(
        "[repo.stages]\nafter_pr_merged = [{{ name = \"head\", run = [\"sh\", \"-c\", \"git rev-parse HEAD > {}\"] }}]\n",
        evidence.display()
    ));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let task = tasks[0].clone();

    rig.wait_for("one stage record", || {
        stages(&rig, &task).is_some_and(|records| records.len() == 1)
    })
    .await;

    let records = stages(&rig, &task).unwrap();
    assert_eq!(records[0].stage, StageName::AfterPrMerged);
    assert_eq!(records[0].check.as_str(), "head");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(records[0].exit_code, Some(0));
    assert_eq!(records[0].commit.as_str(), rig.remote_tip("main"));
    assert_eq!(
        std::fs::read_to_string(&evidence).unwrap().trim(),
        rig.remote_tip("main")
    );
    assert!(records[0].log.as_path().is_file());
    assert!(
        rig.notifications()
            .iter()
            .all(|notification| !notification.contains("Check head after the merge")),
        "{:?}",
        rig.notifications()
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_failed_check_after_the_merge_notifies_the_human_and_changes_nothing() {
    let (mut rig, team, task) =
        team_with_rules("[repo.stages]\nafter_pr_merged = [{ name = \"broken\", run = [\"sh\", \"-c\", \"exit 3\"] }]\n")
            .await;

    let notification = rig.notification_with("Check broken after the merge").await;

    assert!(notification.contains("broken"), "{notification}");
    assert!(notification.contains("failed"), "{notification}");
    assert!(notification.contains("Nothing was undone."), "{notification}");
    let count = rig
        .notifications()
        .iter()
        .filter(|text| text.contains("Check broken after the merge"))
        .count();
    assert_eq!(count, 1);
    let records = stages(&rig, &task).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(records[0].exit_code, Some(3));
    let state = rig.state();
    let team_state = state.team(&team).unwrap();
    assert!(matches!(
        team_state.item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::Done {
            completion: Completion::Merged { .. }
        }
    ));
    assert_eq!(team_state.rounds().last().unwrap().ended(), Some(RoundEnd::Merged));
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn without_after_pr_merged_checks_a_merge_runs_no_stage() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let task = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.notification_with("is merged").await;

    assert!(stages(&rig, &task).is_none());
    assert!(!rig.home.stages_file(&task).exists());
    rig.stop().await.unwrap();
}
