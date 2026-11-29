//! Publication distinguishes a moved remote base from a lead's own commits.

use agent_core::ids::TaskId;
use agent_core::state::MergeMode;

use super::rig::{ONE, Rig, git, investigator, normal};

/// Holds delivery until the test has moved the remote base and the worktree's tip.
async fn moved_base() -> (Rig, TaskId, String) {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "clean-held-done:Finished,sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let task = tasks[0].clone();
    let tree = rig.worktree(&task);
    rig.wait_for("the held delivery run", || tree.join(".fake-prompt-1").exists())
        .await;
    let old = git(&rig.repo, &["rev-parse", "main"]);
    std::fs::write(rig.repo.join("base-file.txt"), "moved\n").unwrap();
    git(&rig.repo, &["add", "base-file.txt"]);
    git(&rig.repo, &["commit", "-q", "-m", "Move the remote base"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    git(&rig.repo, &["reset", "--hard", old.trim()]);
    git(&tree, &["fetch", "-q", "origin", "main"]);
    git(&tree, &["reset", "--hard", "origin/main"]);
    let remote = git(&tree, &["rev-parse", "origin/main"]);
    assert_ne!(old, remote);
    assert_eq!(git(&tree, &["rev-parse", "main"]), old);
    git(&tree, &["update-ref", "refs/remotes/origin/main", old.trim()]);
    assert_eq!(git(&tree, &["rev-parse", "origin/main"]), old);
    (rig, task, remote)
}

#[tokio::test]
async fn a_done_lead_whose_branch_is_the_moved_remote_base_is_sent_back_and_no_pr_is_asked() {
    let (mut rig, task, remote) = moved_base().await;
    std::fs::write(rig.worktree(&task).join(".fake-release-1"), "").unwrap();
    rig.wait_for("a send-back run or an incorrect publication", || {
        (rig.kept_runs(&task) >= 2
            && rig
                .repo
                .join(".git/fake-records")
                .join(task.as_str())
                .join(".fake-prompt-2")
                .exists())
            || !rig.github.pulls().is_empty()
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(rig.github.calls("POST", "/repos/octo/example/pulls").len(), 0);
    assert_eq!(rig.kept_runs(&task), 2, "the solo coordinator must be woken once");
    let correction = rig.kept_prompt(&task, 2);
    assert_eq!(correction.matches("no commit of its own").count(), 1, "{correction}");
    assert_eq!(git(&rig.worktree(&task), &["rev-parse", "HEAD"]), remote);
}

#[tokio::test]
async fn a_done_lead_with_a_commit_on_the_moved_base_is_published() {
    let (mut rig, task, base) = moved_base().await;
    let tree = rig.worktree(&task);
    std::fs::write(tree.join("own-work.txt"), "a real change\n").unwrap();
    git(&tree, &["add", "own-work.txt"]);
    git(&tree, &["commit", "-q", "-m", "Complete the item on the moved base"]);
    let tip = git(&tree, &["rev-parse", "HEAD"]);
    std::fs::write(tree.join(".fake-release-1"), "").unwrap();
    rig.wait_for("the pull request", || !rig.github.pulls().is_empty())
        .await;
    rig.stop().await.unwrap();

    assert_eq!(rig.github.calls("POST", "/repos/octo/example/pulls").len(), 1);
    let pulls = rig.github.pulls();
    assert_eq!(pulls.len(), 1);
    assert_ne!(tip, base);
    assert_eq!(rig.remote_tip(&pulls[0].head), tip.trim());
    assert_eq!(rig.kept_runs(&task), 1);
}
