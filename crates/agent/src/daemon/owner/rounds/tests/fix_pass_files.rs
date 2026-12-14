//! Findings are delivered in full before a lead starts answering them.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::state::MergeMode;

#[tokio::test]
async fn the_description_file_belongs_to_the_selected_fix_only() {
    let (mut rig, _, task) = two_pending_fixes().await;
    rig.stop().await.unwrap();
    let prompt = rig.kept_prompt(&task, 3);
    let (_, instruction) = prompt
        .split_once("# YOUR PART OF THE PULL REQUEST DESCRIPTION")
        .unwrap();
    let path = rig.home.task_dir(&task).join("description-2.1.md");
    assert!(instruction.contains(path.to_str().unwrap()), "{instruction}");
    assert!(!instruction.contains("description-1.1.md"), "{instruction}");
}

/// The same issue survives verification and therefore starts a second fix pass.
const CHANGES_AGAIN: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — café regression missing → add it\\n   CHECK: read src/lib.rs:7";

#[tokio::test]
async fn two_prs_of_one_task_have_findings_files_of_their_own() {
    let rig = Rig::new(&[normal("claude-1", "work")], 1, false).await;
    let task = "task-20261128-000000-ab12".parse().unwrap();
    std::fs::create_dir_all(rig.home.records_dir(&task)).unwrap();
    for (pr, text) in [(1, "first PR: café"), (2, "second PR: résumé")] {
        let path = rig
            .home
            .records_dir(&task)
            .join(format!("fix-pass-1-pr{pr}-findings.md"));
        std::fs::write(path, text).unwrap();
    }
    for (pr, text) in [(1, "first PR: café"), (2, "second PR: résumé")] {
        let read = rig
            .home
            .read_fix_pass_findings(
                &task,
                agent_core::state::PrNumber::new(std::num::NonZeroU32::new(pr).unwrap()),
                1,
                4096,
            )
            .await
            .unwrap();
        assert_eq!(read.map(|file| file.text), Some(text.to_owned()));
    }
}

#[tokio::test]
async fn a_pass_begun_by_an_older_daemon_reads_the_old_file_name() {
    let rig = Rig::new(&[normal("claude-1", "work")], 1, false).await;
    let task = "task-20261128-000000-ab12".parse().unwrap();
    std::fs::create_dir_all(rig.home.records_dir(&task)).unwrap();
    let legacy = rig.home.records_dir(&task).join("fix-pass-2-findings.md");
    std::fs::write(legacy, "legacy café finding").unwrap();
    let pr = agent_core::state::PrNumber::new(std::num::NonZeroU32::new(7).unwrap());
    let read = rig.home.read_fix_pass_findings(&task, pr, 2, 4096).await.unwrap();
    assert_eq!(read.map(|file| file.text), Some("legacy café finding".to_owned()));
    std::fs::write(
        rig.home.records_dir(&task).join("fix-pass-2-pr7-findings.md"),
        "current finding",
    )
    .unwrap();
    let read = rig.home.read_fix_pass_findings(&task, pr, 2, 4096).await.unwrap();
    assert_eq!(read.map(|file| file.text), Some("current finding".to_owned()));
}

#[tokio::test]
async fn the_second_fix_pass_names_the_file_of_its_own_review_and_the_file_exists_before_the_run() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work,fix-list-held"),
            investigator("inv-r1", CHANGES_AGAIN),
            investigator("inv-r2", "verify:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        3,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let worktree = rig.worktree(&tasks[0]);
    rig.wait_for("the second fix run to list its findings", || {
        worktree.join(".fake-started-3").exists()
    })
    .await;
    rig.stop().await.unwrap();
    let expected = rig.home.task_dir(&tasks[0]).join("fix-pass-2-pr1-findings.md");
    let named = expected.display().to_string();
    assert!(rig.kept_prompt(&tasks[0], 3).contains(&named));
    let listed = std::fs::read_to_string(worktree.join(".fake-findings-3")).unwrap();
    assert!(listed.lines().any(|line| line == named), "{listed}");
    assert!(
        std::fs::read_to_string(expected)
            .unwrap()
            .contains("café regression missing")
    );
}

#[tokio::test]
async fn the_correction_carries_the_text_of_every_finding_it_names() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work:99"),
            investigator("inv-r1", "review-reasons"),
            investigator("inv-r2", "review-reasons"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("The lead's fix response was refused").await;
    rig.stop().await.unwrap();

    let prompt = rig.kept_prompt(&tasks[0], 3);
    let start = prompt.find("# CORRECT YOUR FIX RESPONSE").unwrap();
    let end = prompt.find("# YOUR PART OF THE PULL REQUEST DESCRIPTION").unwrap();
    let correction = prompt.get(start..end).unwrap();

    for number in [1, 3] {
        assert!(correction.contains(&format!("FINDING {number}: FIXED or EXPLAINED")));
    }
    assert_eq!(
        correction.matches("café regression missing → add it").count(),
        2,
        "each of the two named blocking findings must have its full text: {correction}"
    );
    assert_eq!(correction.matches("CHECK: read src/lib.rs:7").count(), 2);
}

/// A stopped daemon with two independent PRs waiting for its solo lead; PR 2 was requested first.
async fn two_pending_fixes() -> (Rig, agent_core::ids::TeamId, agent_core::ids::TaskId) {
    use super::rig::{PARALLEL, git, open_store};
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-held:1,fix-held:1,fix-held:1"),
            investigator("inv-r1", CHANGES_AGAIN),
            investigator("inv-r2", "verify:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        3,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let task = tasks[0].clone();
    let worktree = rig.worktree(&task);
    rig.wait_for("the first held fix", || worktree.join(".fake-started-2").exists())
        .await;
    rig.stop().await.unwrap();
    git(&worktree, &["branch", "second-fix"]);
    git(&worktree, &["push", "origin", "second-fix"]);
    assert_eq!(rig.github.foreign_pull("second-fix"), 2);
    let mut saved: serde_json::Value = serde_json::from_str(&rig.state().to_json().unwrap()).unwrap();
    let found = &mut saved["teams"][0];
    found["task_list"] = PARALLEL.into();
    let mut second = found["items"][0].clone();
    second["id"] = "2.1".into();
    second["phase"]["pr"]["number"] = 2.into();
    second["phase"]["pr"]["branch"] = "second-fix".into();
    second["phase"]["branch"] = "second-fix".into();
    for review in second["fix_passes"][0]["requested_by"].as_array_mut().unwrap() {
        review["requested_at"] = "2020-11-28T01:00:00Z".into();
    }
    for entry in second["findings"]["entries"].as_array_mut().unwrap() {
        entry["finding"]["text"] = "second PR only → repair it".into();
    }
    found["items"].as_array_mut().unwrap().push(second);
    let mut round = found["rounds"][0].clone();
    round["id"] = "round-20261128-000000-xy12".into();
    round["item"] = "2.1".into();
    found["rounds"].as_array_mut().unwrap().push(round);
    let state = agent_core::state::State::from_json(&saved.to_string()).unwrap();
    let store = open_store(&rig).await;
    store.save(&state).await.unwrap();
    drop(store);
    rig.start().await;
    rig.wait_for("the selected held fix", || worktree.join(".fake-started-3").exists())
        .await;
    (rig, team, task)
}

#[tokio::test]
async fn a_solo_lead_with_two_prs_in_fix_passes_gets_one_prompt_with_one_pr() {
    let (mut rig, _, task) = two_pending_fixes().await;
    rig.stop().await.unwrap();
    let prompt = rig.kept_prompt(&task, 3);
    let fix = prompt
        .get(
            prompt
                .find("The fix pass")
                .or_else(|| prompt.find("# THE REVIEWERS"))
                .unwrap()..,
        )
        .unwrap();
    assert!(fix.contains("second PR only → repair it"), "{fix}");
    assert!(!fix.contains("café regression missing"), "{fix}");
    assert_eq!(
        super::rig::git(&rig.worktree(&task), &["branch", "--show-current"]),
        "second-fix"
    );
}

#[tokio::test]
async fn the_response_is_booked_for_the_pr_the_prompt_named_only() {
    let (mut rig, team, task) = two_pending_fixes().await;
    std::fs::write(rig.worktree(&task).join(".fake-release-3"), "go").unwrap();
    let state = rig
        .state_where("the selected PR response", |state| {
            state
                .team(&team)
                .unwrap()
                .item("2.1".parse().unwrap())
                .unwrap()
                .findings()
                .and_then(|ledger| ledger.disputes())
                .is_some_and(|disputes| disputes.checked_run.is_some())
        })
        .await;
    rig.stop().await.unwrap();
    let first = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
    assert_eq!(first.findings().unwrap().disputes().unwrap().checked_run, None);
    assert_eq!(first.findings().unwrap().verification().unwrap().lead_message, None);
}

#[tokio::test]
async fn the_second_pr_is_not_sent_back_while_the_first_is_fixed() {
    let (mut rig, team, task) = two_pending_fixes().await;
    std::fs::write(rig.worktree(&task).join(".fake-release-3"), "go").unwrap();
    let worktree = rig.worktree(&task);
    rig.wait_for("the next independent fix", || worktree.join(".fake-started-4").exists())
        .await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let first = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
    assert!(matches!(first.phase(), agent_core::state::ItemPhase::Fixing { .. }));
    assert_eq!(first.findings().unwrap().disputes().unwrap().checked_run, None);
    assert!(!rig.kept_prompt(&task, 4).contains("no commit of its own"));
}

#[tokio::test]
async fn the_second_fix_pass_starts_after_the_first_pr_is_back_in_review() {
    let (mut rig, team, task) = two_pending_fixes().await;
    std::fs::write(rig.worktree(&task).join(".fake-release-3"), "go").unwrap();
    let worktree = rig.worktree(&task);
    rig.wait_for("the next independent fix", || worktree.join(".fake-started-4").exists())
        .await;
    let state = rig
        .state_where("the selected PR's next review to finish", |state| {
            state
                .team(&team)
                .unwrap()
                .item("2.1".parse().unwrap())
                .unwrap()
                .completed_review_passes()
                == 2
        })
        .await;
    rig.stop().await.unwrap();
    assert_eq!(
        state
            .team(&team)
            .unwrap()
            .item("2.1".parse().unwrap())
            .unwrap()
            .completed_review_passes(),
        2
    );
    let prompt = rig.kept_prompt(&task, 4);
    assert!(prompt.contains("café regression missing"));
    assert!(!prompt.contains("second PR only → repair it"));
}

#[tokio::test]
async fn a_response_to_a_merged_pr_is_not_booked_for_the_waiting_pr() {
    let (mut rig, team, task) = two_pending_fixes().await;
    rig.github.merged_by_a_human(2);
    rig.state_where("the selected PR to complete during its fix run", |state| {
        matches!(
            state.team(&team).unwrap().item("2.1".parse().unwrap()).unwrap().phase(),
            agent_core::state::ItemPhase::Done { .. }
        )
    })
    .await;
    std::fs::write(rig.worktree(&task).join(".fake-release-3"), "go").unwrap();
    rig.wait_for("the waiting PR's own fix run", || {
        rig.worktree(&task).join(".fake-started-4").exists()
    })
    .await;
    let state = rig.state();
    rig.stop().await.unwrap();
    let waiting = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
    assert_eq!(waiting.findings().unwrap().verification().unwrap().lead_message, None);
    assert_eq!(waiting.findings().unwrap().disputes().unwrap().checked_run, None);
}

#[tokio::test]
async fn a_legacy_correction_restored_after_a_restart_includes_its_findings_text() {
    use super::rig::open_store;
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work:99,fix-held:1,answer:1"),
            investigator("inv-r1", "review-reasons"),
            investigator("inv-r2", "review-reasons"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let task = &tasks[0];
    rig.wait_for("the held correction run", || {
        rig.worktree(task).join(".fake-started-3").exists()
    })
    .await;
    rig.stop().await.unwrap();
    let mut saved: serde_json::Value = serde_json::from_str(&rig.state().to_json().unwrap()).unwrap();
    saved["teams"][0]["items"][0]["findings"]["disputes"]["correction"] =
        "# CORRECT YOUR FIX RESPONSE\nFINDING 1: FIXED or EXPLAINED\nRead fix-pass-1-findings.md".into();
    let state = agent_core::state::State::from_json(&saved.to_string()).unwrap();
    let store = open_store(&rig).await;
    store.save(&state).await.unwrap();
    drop(store);
    rig.start().await;
    let prompt = rig.prompt(task, 4).await;
    rig.stop().await.unwrap();
    let start = prompt.find("# CORRECT YOUR FIX RESPONSE").unwrap();
    let end = prompt.find("# YOUR PART OF THE PULL REQUEST DESCRIPTION").unwrap();
    let correction = prompt.get(start..end).unwrap();
    assert!(correction.contains("FINDING 1: FIXED or EXPLAINED"));
    assert!(correction.contains("café regression missing → add it"), "{correction}");
    assert!(correction.contains("CHECK: read src/lib.rs:7"), "{correction}");
}
