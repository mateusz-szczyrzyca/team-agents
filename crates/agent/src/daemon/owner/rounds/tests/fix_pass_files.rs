//! Findings are delivered in full before a lead starts answering them.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::state::MergeMode;

/// The same issue survives verification and therefore starts a second fix pass.
const CHANGES_AGAIN: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — café regression missing → add it\\n   CHECK: read src/lib.rs:7";

#[tokio::test]
async fn two_prs_of_one_task_have_findings_files_of_their_own() {
    let rig = Rig::new(&[normal("claude-1", "work")], 1, false).await;
    let task = "task-20261128-000000-ab12".parse().unwrap();
    std::fs::create_dir_all(rig.home.task_dir(&task)).unwrap();
    for (pr, text) in [(1, "first PR: café"), (2, "second PR: résumé")] {
        let path = rig.home.task_dir(&task).join(format!("fix-pass-1-pr{pr}-findings.md"));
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
    std::fs::create_dir_all(rig.home.task_dir(&task)).unwrap();
    let legacy = rig.home.task_dir(&task).join("fix-pass-2-findings.md");
    std::fs::write(legacy, "legacy café finding").unwrap();
    let pr = agent_core::state::PrNumber::new(std::num::NonZeroU32::new(7).unwrap());
    let read = rig.home.read_fix_pass_findings(&task, pr, 2, 4096).await.unwrap();
    assert_eq!(read.map(|file| file.text), Some("legacy café finding".to_owned()));
    std::fs::write(
        rig.home.task_dir(&task).join("fix-pass-2-pr7-findings.md"),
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
