//! `[repo.stages] after_pr_merged` checks run through the gate service on the merge commit after the harness merges
//! a pull request; a failed check tells the human and changes nothing.

use agent_core::config::StageName;
use agent_core::ids::TaskId;
use agent_core::state::{Completion, ItemPhase, MergeMode, RoundEnd, StageCheckOutcome, StageCheckRecord};

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::state::PrNumber;
use crate::daemon::owner::fixture::{Daemon, LogEvents};
use tracing_subscriber::layer::SubscriberExt;

/// A rules file with one `after_pr_merged` check `name` that runs `script`.
fn after_merge_rules(name: &str, script: &str) -> String {
    let run = serde_json::to_string(script).unwrap();
    format!("[repo.stages]\nafter_pr_merged = [{{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }}]\n")
}

/// A rig whose lead finishes one item and whose two reviewers approve it.
async fn autopilot_rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// Waits until `task` has at least `count` saved stage records and returns them.
async fn stage_records(rig: &Rig, task: &TaskId, count: usize) -> Vec<StageCheckRecord> {
    rig.wait_for(&format!("{count} stage record(s) of {task}"), || {
        std::fs::read(rig.home.stages_file(task))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
            .is_some_and(|records| records.len() >= count)
    })
    .await;
    serde_json::from_slice(&std::fs::read(rig.home.stages_file(task)).unwrap()).unwrap()
}

#[tokio::test]
async fn a_check_after_the_merge_runs_on_the_merge_commit_and_its_pass_tells_nothing() {
    let mut rig = autopilot_rig().await;
    let head = rig.home.root().join("merge-head");
    let script = format!("git rev-parse HEAD > {}; exit 0", head.display());
    rig.write_rules(&after_merge_rules("head", &script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let merge_commit = rig.remote_tip("main");
    let records = stage_records(&rig, &lead, 1).await;
    rig.notification_with("is merged").await;
    rig.notification_with("is finished").await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::AfterPrMerged);
    assert_eq!(records[0].check.as_str(), "head");
    assert_eq!(records[0].commit.as_str(), merge_commit);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(records[0].exit_code, Some(0));
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), merge_commit);
    assert!(records[0].log.as_path().is_file());
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is merged")).count(),
        1,
        "{notifications:?}"
    );
    assert!(
        notifications
            .iter()
            .all(|text| !text.contains("Check head") && !text.contains("Nothing was undone")),
        "{notifications:?}"
    );
}

#[tokio::test]
async fn a_failed_check_after_the_merge_notifies_the_human_and_changes_nothing() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_rules("publish-check", "exit 3"));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let notification = rig
        .notification_with("Check publish-check after the merge of pull request 1")
        .await;
    let state = rig.state();
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::AfterPrMerged);
    assert_eq!(records[0].check.as_str(), "publish-check");
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(records[0].exit_code, Some(3));
    assert!(notification.contains("publish-check"), "{notification}");
    assert!(notification.contains("failed"), "{notification}");
    assert!(notification.contains("Nothing was undone"), "{notification}");
    let notifications = rig.notifications();
    let failures: Vec<_> = notifications
        .iter()
        .filter(|text| text.contains("Check publish-check"))
        .collect();
    assert_eq!(failures.len(), 1, "{notifications:?}");

    let team_state = state.team(&team).expect("team in state");
    let item = team_state.item("1.1".parse().unwrap()).expect("item in team");
    assert!(
        matches!(
            item.phase(),
            ItemPhase::Done {
                completion: Completion::Merged { .. }
            }
        ),
        "item phase: {:?}",
        item.phase()
    );
    let round = team_state.rounds().last().expect("last round");
    assert_eq!(round.ended(), Some(RoundEnd::Merged));
}

#[tokio::test]
async fn a_merge_without_a_reported_commit_logs_that_the_after_merge_checks_are_skipped() {
    let daemon = Daemon::new(&crate::fixtures::solo_state(), None);
    daemon.rules(
        "[repo.stages]\nafter_pr_merged = [{ name = \"check\", run = [\"true\"] }]\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let team = crate::fixtures::team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = PrNumber::new(std::num::NonZeroU32::new(1).unwrap());
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    owner
        .start_after_pr_merged_stage(&team, &lead, pr, None)
        .await;

    let rows = logs.named("github_call_failed");
    assert_eq!(rows.len(), 1, "{rows:?}");
}

#[tokio::test]
async fn without_after_pr_merged_checks_a_merge_runs_no_stage() {
    let mut rig = autopilot_rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.notification_with("is merged").await;
    rig.notification_with("is finished").await;
    rig.stop().await.unwrap();

    assert!(!rig.home.stages_file(&lead).exists());
}
