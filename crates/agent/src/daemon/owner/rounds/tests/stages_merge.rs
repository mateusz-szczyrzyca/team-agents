//! `[repo.stages] before_pr_merged` checks run on the commit about to be merged: the gated head of a per-item team (the
//! base merged into the branch) and the approved head of an integration team. A failed check stops the merge and sends
//! the round to a fix pass; without checks the merge is as before.

use std::path::Path;

use agent_core::config::StageName;
use agent_core::ids::TaskId;
use agent_core::state::{ItemPhase, MergeMode, StageCheckOutcome, StageCheckRecord};

use super::rig::{ONE, Rig, git, investigator, normal};

/// A rules file with one `before_pr_merged` check `name` that runs `script`.
fn merge_rules(name: &str, script: &str) -> String {
    let run = serde_json::to_string(script).unwrap();
    format!("[repo.stages]\nbefore_pr_merged = [{{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }}]\n")
}

/// A rules file whose `after_pr_published` check `wait` marks `started`, then holds the approved item until `release`
/// exists, and whose `before_pr_merged` check `head` records the commit it judges in `head_file`.
fn wait_then_record_rules(started: &Path, release: &Path, head_file: &Path) -> String {
    let wait = serde_json::to_string(&format!(
        "touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done; exit 0"
    ))
    .unwrap();
    let record = serde_json::to_string(&format!("git rev-parse HEAD > {head_file:?}; exit 0")).unwrap();
    format!(
        "[repo.stages]\nafter_pr_published = [{{ name = \"wait\", run = [\"sh\", \"-c\", {wait}] }}]\n\
         before_pr_merged = [{{ name = \"head\", run = [\"sh\", \"-c\", {record}] }}]\n"
    )
}

/// The rig of a round whose lead finishes one item and whose two reviewers approve it.
async fn approving_rig(lead_scenario: &'static str) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", lead_scenario),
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

/// Makes the team of the rig per item: each member's item gets a pull request of its own.
fn per_item(rig: &Rig) {
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\npublication = \"per-item\"\n"),
    )
    .unwrap();
}

/// Pushes one commit to `main` of the remote, so that the approved branch is behind the base.
fn advance_main(rig: &Rig, file: &str, content: &str) {
    std::fs::write(rig.repo.join(file), content).unwrap();
    git(&rig.repo, &["add", file]);
    git(&rig.repo, &["commit", "-m", "Advance main after approval"]);
    git(&rig.repo, &["push", "origin", "HEAD:main"]);
}

/// The `sha` of every request that asked GitHub to merge a pull request, in the order they came.
fn merged_shas(rig: &Rig) -> Vec<String> {
    rig.github
        .requests()
        .iter()
        .filter(|request| request.method == "PUT" && request.target.ends_with("/merge"))
        .map(|request| {
            let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
            body["sha"].as_str().unwrap().to_owned()
        })
        .collect()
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
async fn a_check_before_merging_runs_on_the_gated_merge_result_of_a_per_item_team() {
    let mut rig = approving_rig("work").await;
    per_item(&rig);
    let started = rig.home.root().join("publish-started");
    let release = rig.home.root().join("publish-release");
    let head_file = rig.home.root().join("merge-head");
    rig.write_rules(&wait_then_record_rules(&started, &release, &head_file));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.wait_for("the check after publishing to start", || started.exists())
        .await;
    rig.state_where("item 1.1 to be approved", |state| {
        state
            .teams()
            .first()
            .and_then(|team| team.item("1.1".parse().unwrap()))
            .is_some_and(|item| matches!(item.phase(), ItemPhase::Approved { .. }))
    })
    .await;
    advance_main(&rig, "new-base.txt", "base advanced\n");
    std::fs::write(&release, "").unwrap();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 2).await;
    let merged = merged_shas(&rig);
    rig.stop().await.unwrap();

    let before: Vec<&StageCheckRecord> = records
        .iter()
        .filter(|record| record.stage == StageName::BeforePrMerged)
        .collect();
    assert_eq!(before.len(), 1, "{records:?}");
    assert_eq!(before[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(merged.len(), 1, "{merged:?}");
    assert_eq!(
        before[0].commit.as_str(),
        merged[0],
        "the check judges the commit that is merged"
    );
    let parents = git(&rig.repo, &["rev-list", "--parents", "-n1", merged[0].as_str()]);
    assert_eq!(
        parents.split_whitespace().count(),
        3,
        "the merged head is the base merged into the branch: {parents}"
    );
    assert_eq!(std::fs::read_to_string(&head_file).unwrap().trim(), merged[0]);
}

#[tokio::test]
async fn a_failed_check_before_merging_stops_the_merge_and_sends_a_fix_pass() {
    let mut rig = approving_rig("work,sleep").await;
    rig.write_rules(&merge_rules(
        "fail-check",
        "printf 'first line\\nlast line of check output\\n'; exit 3",
    ));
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
    assert_eq!(records[0].stage, StageName::BeforePrMerged);
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(records[0].exit_code, Some(3));
    assert!(!merged, "a failed check before merging must not merge");
    let commit = records[0].commit.as_str();
    assert!(
        prompt.contains(&format!(
            "The before_pr_merged check fail-check of this repository failed at {commit} (failed)."
        )),
        "{prompt}"
    );
    assert!(prompt.contains("last line of check output"), "{prompt}");
}

#[tokio::test]
async fn an_integration_team_runs_the_checks_before_merging_on_the_approved_head() {
    let mut rig = approving_rig("work").await;
    let head_file = rig.home.root().join("merge-head");
    rig.write_rules(&merge_rules(
        "head",
        &format!("git rev-parse HEAD > {head_file:?}; exit 0"),
    ));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let approved = rig.remote_tip(&rig.github.pulls()[0].head);
    let records = stage_records(&rig, &lead, 1).await;
    let merged = merged_shas(&rig);
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].stage, StageName::BeforePrMerged);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(
        records[0].commit.as_str(),
        approved,
        "the check judges the approved head"
    );
    assert_eq!(merged, vec![approved], "GitHub merges the head the check passed on");
    assert_eq!(
        std::fs::read_to_string(&head_file).unwrap().trim(),
        records[0].commit.as_str()
    );
}

/// Characterisation: without `before_pr_merged` checks the merge is as before, and no stage check runs.
#[tokio::test]
async fn without_checks_before_merging_the_merge_is_as_before() {
    let mut rig = approving_rig("work").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let merged = merged_shas(&rig);
    rig.stop().await.unwrap();

    assert_eq!(merged.len(), 1, "{merged:?}");
    assert!(
        !rig.home.stages_file(&lead).exists(),
        "no stage check runs without checks"
    );
}

/// An agent check in `before_pr_merged` with no pool worker is recorded `failed` with exit code 2 at once, so the merge
/// is held and the round goes to a fix pass.
#[tokio::test]
async fn an_agent_check_before_merging_does_not_hold_the_merge() {
    let mut rig = approving_rig("work").await;
    rig.write_rules(
        "[repo.stages]\nbefore_pr_merged = [{ name = \"judge\", kind = \"agent\", checklist = \"cl.md\" }]\n",
    );
    let dir = rig.home.rules_dir().join("example");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cl.md"), "does the changelog read?\n").unwrap();
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let records = stage_records(&rig, &lead, 1).await;
    let merged = merged_shas(&rig);
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Failed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(2));
    assert!(merged.is_empty(), "a failed agent check must not merge: {merged:?}");
}

/// A rules file whose `before_pr_merged` check `hold` marks `started`, then holds the merge until `release` exists.
fn hold_before_merge_rules(started: &Path, release: &Path) -> String {
    let hold = serde_json::to_string(&format!(
        "touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done; exit 0"
    ))
    .unwrap();
    format!("[repo.stages]\nbefore_pr_merged = [{{ name = \"hold\", run = [\"sh\", \"-c\", {hold}] }}]\n")
}

/// An integration team merges the head its check passed on: a commit pushed to the pull request while the check runs
/// is not what GitHub is asked to merge.
#[tokio::test]
async fn an_integration_merge_names_the_checked_head_not_one_pushed_during_the_check() {
    let mut rig = approving_rig("work").await;
    let started = rig.home.root().join("check-started");
    let release = rig.home.root().join("check-release");
    rig.write_rules(&hold_before_merge_rules(&started, &release));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.wait_for("the check before merging started", || started.exists())
        .await;
    let branch = rig.github.pulls()[0].head.clone();
    let checked = rig.remote_tip(&branch);
    let tree = git(&rig.origin, &["rev-parse", &format!("{checked}^{{tree}}")]);
    let pushed = git(
        &rig.origin,
        &[
            "commit-tree",
            tree.trim(),
            "-p",
            &checked,
            "-m",
            "A commit pushed during the check",
        ],
    );
    git(
        &rig.origin,
        &["update-ref", &format!("refs/heads/{branch}"), pushed.trim()],
    );
    std::fs::write(&release, "").unwrap();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let merged = merged_shas(&rig);
    rig.stop().await.unwrap();

    assert_eq!(
        records[0].commit.as_str(),
        checked,
        "the check judged the approved head"
    );
    assert_eq!(
        merged,
        vec![checked],
        "GitHub is asked to merge the head that was checked"
    );
}

/// While a `before_pr_merged` check of a per-item merge runs, GitHub is asked for no merge and the base does not move;
/// the check judges the gated head that is on the remote, and the merge then uses exactly that head.
#[tokio::test]
async fn the_gated_merge_of_a_per_item_team_is_asked_only_after_its_checks_passed() {
    let mut rig = approving_rig("work").await;
    per_item(&rig);
    let started = rig.home.root().join("check-started");
    let release = rig.home.root().join("check-release");
    rig.write_rules(&hold_before_merge_rules(&started, &release));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.state_where("item 1.1 to be approved", |state| {
        state
            .teams()
            .first()
            .and_then(|team| team.item("1.1".parse().unwrap()))
            .is_some_and(|item| matches!(item.phase(), ItemPhase::Approved { .. }))
    })
    .await;
    advance_main(&rig, "new-base.txt", "base advanced\n");
    let base_advanced = git(&rig.origin, &["rev-parse", "refs/heads/main"]);
    rig.wait_for("the check before merging started", || started.exists())
        .await;
    let branch = rig.github.pulls()[0].head.clone();
    let base_while_held = git(&rig.origin, &["rev-parse", "refs/heads/main"]);
    let held = rig.remote_tip(&branch);
    let merges_while_held = merged_shas(&rig);
    std::fs::write(&release, "").unwrap();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let merged = merged_shas(&rig);
    rig.stop().await.unwrap();

    let before: Vec<&StageCheckRecord> = records
        .iter()
        .filter(|record| record.stage == StageName::BeforePrMerged)
        .collect();
    assert_eq!(before.len(), 1, "{records:?}");
    assert!(
        merges_while_held.is_empty(),
        "no merge is asked while the check runs: {merges_while_held:?}"
    );
    assert_eq!(
        base_while_held, base_advanced,
        "the base does not move while the check runs"
    );
    assert_eq!(
        before[0].commit.as_str(),
        held,
        "the check judges the gated head on the remote"
    );
    assert_eq!(merged, vec![held], "the merge uses exactly the checked head");
}

/// A failed `before_pr_merged` check of a per-item merge leaves the gated head unmerged: GitHub is asked for no merge
/// and the base does not move.
#[tokio::test]
async fn a_failed_check_before_merging_of_a_per_item_team_asks_for_no_merge() {
    let mut rig = approving_rig("work,sleep").await;
    per_item(&rig);
    rig.write_rules(&merge_rules("fail-check", "exit 3"));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.state_where("item 1.1 to be approved", |state| {
        state
            .teams()
            .first()
            .and_then(|team| team.item("1.1".parse().unwrap()))
            .is_some_and(|item| matches!(item.phase(), ItemPhase::Approved { .. }))
    })
    .await;
    advance_main(&rig, "new-base.txt", "base advanced\n");
    let base_advanced = git(&rig.origin, &["rev-parse", "refs/heads/main"]);
    rig.item_where("1.1", "fixing", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let merges = merged_shas(&rig);
    let base_after = git(&rig.origin, &["rev-parse", "refs/heads/main"]);
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert!(merges.is_empty(), "a failed check asks GitHub for no merge: {merges:?}");
    assert_eq!(base_after, base_advanced, "the base does not move after a failed check");
}
