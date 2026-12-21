//! `[repo.stages] after_pr_published` checks run on every tip pushed to a pull request, the merge waits for them at
//! the approved tip, and a failed check sends the approved round to a fix pass with its output.

use std::num::NonZeroU32;

use agent_core::config::StageName;
use agent_core::ids::TaskId;
use agent_core::state::{ItemPhase, MergeMode, StageCheckOutcome, StageCheckRecord};

use super::rig::{ONE, Rig, investigator, normal};

/// A rules file with one `after_pr_published` check `name` that runs `script`.
fn after_publish_rules(name: &str, script: &str) -> String {
    let run = serde_json::to_string(script).unwrap();
    format!("[repo.stages]\nafter_pr_published = [{{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }}]\n")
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

/// A rig whose lead commits the item and then fixes it once, with the given `fix_passes` limit.
async fn fixing_rig(fix_passes: u32) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work"),
            investigator(
                "inv-r1",
                "done:VERDICT: APPROVE\\nSUMMARY: fine,verify:VERDICT: APPROVE\\nSUMMARY: fixed",
            ),
            investigator(
                "inv-r2",
                "done:VERDICT: APPROVE\\nSUMMARY: fine,verify:VERDICT: APPROVE\\nSUMMARY: fixed",
            ),
        ],
        fix_passes,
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
async fn a_check_after_publishing_runs_on_the_opened_tip() {
    let mut rig = autopilot_rig().await;
    let head = rig.home.root().join("opened-head");
    let script = format!("git rev-parse HEAD > {}; exit 0", head.display());
    rig.write_rules(&after_publish_rules("head", &script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.wait_for("the check after publishing to record the head", || {
        std::fs::read_to_string(&head).is_ok_and(|text| !text.trim().is_empty())
    })
    .await;
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let pull = rig.github.pulls().into_iter().next().unwrap();
    let pr_head = rig.remote_tip(&pull.head);
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::AfterPrPublished);
    assert_eq!(records[0].check.as_str(), "head");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), pr_head);
    assert_eq!(records[0].commit.as_str(), pr_head);
}

#[tokio::test]
async fn the_merge_waits_for_the_checks_after_publishing_and_merges_when_they_pass() {
    let mut rig = autopilot_rig().await;
    let started = rig.home.root().join("check-started");
    let release = rig.home.root().join("check-release");
    let script = format!("touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done; exit 0");
    rig.write_rules(&after_publish_rules("wait", &script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.wait_for("the check after publishing to start", || started.exists())
        .await;
    let state = rig
        .state_where("item 1.1 to be approved or merged", |state| {
            state
                .teams()
                .first()
                .and_then(|team| team.item("1.1".parse().unwrap()))
                .is_some_and(|item| matches!(item.phase(), ItemPhase::Approved { .. } | ItemPhase::Done { .. }))
        })
        .await;
    let team = state.teams().first().unwrap();
    assert!(
        matches!(
            team.item("1.1".parse().unwrap()).unwrap().phase(),
            ItemPhase::Approved { .. }
        ),
        "the merge waits for the check"
    );
    std::fs::write(&release, "").unwrap();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
}

#[tokio::test]
async fn a_failed_check_after_publishing_sends_the_approved_round_to_a_fix_pass_with_its_output() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    let script = "printf 'first line\\nlast line of check output\\n'; exit 3";
    rig.write_rules(&after_publish_rules("fail-check", script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "fixing", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let prompt = rig.prompt(&lead, 2).await;
    let merged = rig.github.pulls()[0].merged;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(records[0].exit_code, Some(3));
    assert!(!merged, "a failed check must not merge");
    let commit = records[0].commit.as_str();
    assert!(
        prompt.contains(&format!(
            "The after_pr_published check fail-check of this repository failed at {commit} (failed). Fix the cause on this branch; the check itself is the human's and cannot be changed by a pull request."
        )),
        "{prompt}"
    );
    assert!(prompt.contains("last line of check output"), "{prompt}");
}

#[tokio::test]
async fn a_fixed_tip_runs_the_checks_again_and_then_merges() {
    let mut rig = fixing_rig(5).await;
    let counter = rig.home.root().join("check-runs");
    let head = rig.home.root().join("passing-head");
    let script = format!(
        "echo run >> {counter:?}; if [ \"$(wc -l < {counter:?})\" -eq 1 ]; then echo 'first run failed'; exit 1; fi; git rev-parse HEAD > {head:?}; exit 0"
    );
    rig.write_rules(&after_publish_rules("rerun", &script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 2).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(records[0].exit_code, Some(1));
    assert_eq!(records[1].outcome, StageCheckOutcome::Passed);
    assert_ne!(records[0].commit, records[1].commit);
    assert_eq!(
        std::fs::read_to_string(&head).unwrap().trim(),
        records[1].commit.as_str()
    );
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 2);
}

#[tokio::test]
async fn at_the_fix_pass_limit_a_failed_check_asks_the_human() {
    let mut rig = fixing_rig(1).await;
    rig.write_rules(&after_publish_rules("always-fails", "echo 'still broken'; exit 1"));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let question = rig.home.questions_file(&lead, NonZeroU32::MIN);

    rig.wait_for("the stage failure question", || question.exists()).await;
    let text = std::fs::read_to_string(&question).unwrap();
    let merged = rig.github.pulls()[0].merged;
    rig.stop().await.unwrap();

    assert!(!merged, "the fix-pass limit must not merge");
    assert!(text.contains("after_pr_published"), "{text}");
    assert!(text.contains("always-fails"), "{text}");
    assert!(text.contains("fix-pass limit"), "{text}");
}

#[tokio::test]
async fn without_checks_after_publishing_the_merge_does_not_wait() {
    let mut rig = autopilot_rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    assert!(!rig.home.stages_file(&lead).exists());
}
