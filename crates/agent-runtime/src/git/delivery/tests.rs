//! Delivery checks run against isolated real repositories, never the network.

use super::*;
use crate::git::{CommitIdentity, Git};
use std::path::Path;
use std::process::Command;

fn raw(dir: &Path, args: &[&str]) -> std::io::Result<()> {
    let result = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .output()?;
    if !result.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8(result.stderr).map_err(std::io::Error::other)?,
        ));
    }
    Ok(())
}

#[tokio::test]
async fn delivery_proof_accepts_only_clean_contained_item_tips() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    raw(root, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(root.join("内容.txt"), "base").unwrap();
    raw(root, &["add", "."]).unwrap();
    raw(root, &["commit", "-qm", "Base"]).unwrap();
    raw(root, &["branch", "actual-pr"]).unwrap();
    raw(root, &["switch", "-qc", "item"]).unwrap();
    let git = Git::new(
        root.to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
    )
    .with_env("GIT_CONFIG_GLOBAL".parse().unwrap(), "/dev/null")
    .with_env("GIT_CONFIG_NOSYSTEM".parse().unwrap(), "1");
    let item = "item".parse().unwrap();
    let pr = "actual-pr".parse().unwrap();
    let base = Revision::Branch("main".parse().unwrap());
    git.verify_delivery(&item, &pr, &base).await.unwrap();
    // An already merged PR may have had its branch removed.
    git.verify_delivery(&item, &"deleted-pr".parse().unwrap(), &base)
        .await
        .unwrap();
    std::fs::write(root.join("untracked.txt"), "work").unwrap();
    assert!(matches!(
        git.verify_delivery(&item, &pr, &base).await,
        Err(DeliveryGitError::Dirty)
    ));
    raw(root, &["add", "."]).unwrap();
    raw(root, &["commit", "-qm", "Item work"]).unwrap();
    assert!(matches!(
        git.verify_delivery(&item, &pr, &base).await,
        Err(DeliveryGitError::OwnCommits)
    ));
    raw(root, &["branch", "-f", "actual-pr", "item"]).unwrap();
    git.verify_delivery(&item, &pr, &base).await.unwrap();
    std::fs::write(root.join("内容.txt"), "tracked work").unwrap();
    assert!(matches!(
        git.verify_delivery(&item, &pr, &base).await,
        Err(DeliveryGitError::Dirty)
    ));
    raw(root, &["restore", "."]).unwrap();
    raw(root, &["switch", "-q", "main"]).unwrap();
    assert!(matches!(
        git.verify_delivery(&item, &pr, &base).await,
        Err(DeliveryGitError::Checkout)
    ));
}

#[tokio::test]
async fn delivery_proof_preserves_errors_for_every_required_reference_and_tree() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = Git::new(
        root.to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
    );
    let item = "item".parse().unwrap();
    let pr = "actual-pr".parse().unwrap();
    let base = Revision::Branch("main".parse().unwrap());
    assert!(matches!(
        git.verify_delivery(&item, &pr, &base).await,
        Err(DeliveryGitError::Read {
            read: DeliveryRead::Tree,
            ..
        })
    ));
    raw(root, &["init", "-q", "-b", "main"]).unwrap();
    assert!(matches!(
        git.verify_delivery(&item, &pr, &base).await,
        Err(DeliveryGitError::Read {
            read: DeliveryRead::Head,
            ..
        })
    ));
    raw(root, &["commit", "--allow-empty", "-qm", "Base"]).unwrap();
    assert!(matches!(
        git.verify_delivery(&item, &pr, &base).await,
        Err(DeliveryGitError::Read {
            read: DeliveryRead::Item,
            ..
        })
    ));
    raw(root, &["branch", "item"]).unwrap();
    let absent = Revision::Branch("absent".parse().unwrap());
    assert!(matches!(
        git.verify_delivery(&item, &pr, &absent).await,
        Err(DeliveryGitError::Read {
            read: DeliveryRead::Base,
            ..
        })
    ));
    raw(root, &["switch", "-q", "item"]).unwrap();
    raw(root, &["commit", "--allow-empty", "-qm", "Own commit"]).unwrap();
    assert!(matches!(
        git.verify_delivery(&item, &pr, &base).await,
        Err(DeliveryGitError::Read {
            read: DeliveryRead::PullRequest,
            ..
        })
    ));
}

/// A real squash graph and legacy team allow receipt and ancestry evidence to vary independently.
fn squash_graph() -> (tempfile::TempDir, Git, agent_core::state::Team) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    raw(root, &["init", "-q", "-b", "main"]).unwrap();
    raw(root, &["commit", "--allow-empty", "-qm", "Base"]).unwrap();
    raw(root, &["branch", "old-base"]).unwrap();
    raw(root, &["switch", "-qc", "item"]).unwrap();
    std::fs::write(root.join("内容.txt"), "first").unwrap();
    raw(root, &["add", "."]).unwrap();
    raw(root, &["commit", "-qm", "First"]).unwrap();
    raw(root, &["branch", "prior"]).unwrap();
    std::fs::write(root.join("内容.txt"), "final").unwrap();
    raw(root, &["commit", "-qam", "Final"]).unwrap();
    raw(root, &["switch", "-q", "main"]).unwrap();
    raw(root, &["merge", "--squash", "item"]).unwrap();
    raw(root, &["commit", "-qm", "Squash"]).unwrap();
    let git = Git::new(
        root.to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
    )
    .with_env("GIT_CONFIG_GLOBAL".parse().unwrap(), "/dev/null")
    .with_env("GIT_CONFIG_NOSYSTEM".parse().unwrap(), "1");
    let team = serde_json::from_str(include_str!(
        "../../../../agent-core/tests/fixtures/team-before-merge-receipts.json"
    ))
    .unwrap();
    (dir, git, team)
}

/// Retains evidence on either an item or its completed split round, without changing its team.
async fn with_squash_receipt(git: &Git, team: &agent_core::state::Team, on_round: bool) -> agent_core::state::Team {
    let head = git.rev_parse(&Revision::Branch("item".parse().unwrap())).await.unwrap();
    let commit = git.rev_parse(&Revision::Branch("main".parse().unwrap())).await.unwrap();
    let mut value = serde_json::to_value(team).unwrap();
    if on_round {
        value["rounds"][0]["merge_receipt"] = serde_json::json!({
            "pr": value["items"][1]["phase"]["completion"]["pr"], "head": head, "commit": commit
        });
    } else {
        value["items"][1]["phase"]["completion"]["merged_head"] = serde_json::json!(head);
        value["items"][1]["phase"]["completion"]["merge_commit"] = serde_json::json!(commit);
    }
    serde_json::from_value(value).unwrap()
}

#[tokio::test]
async fn a_squash_merged_branch_counts_as_merged() {
    let (_dir, git, team) = squash_graph();
    for on_round in [false, true] {
        let team = with_squash_receipt(&git, &team, on_round).await;
        for branch in ["item", "prior"] {
            assert!(
                git.is_merged(
                    &Revision::Branch(branch.parse().unwrap()),
                    &Revision::Branch("main".parse().unwrap()),
                    &team
                )
                .await
                .unwrap(),
                "{branch}, round={on_round}"
            );
        }
    }
}

#[tokio::test]
async fn a_branch_with_commits_after_the_merged_head_is_not_merged() {
    let (dir, git, team) = squash_graph();
    let team = with_squash_receipt(&git, &team, false).await;
    raw(dir.path(), &["switch", "-q", "item"]).unwrap();
    raw(dir.path(), &["commit", "--allow-empty", "-qm", "More work"]).unwrap();
    assert!(
        !git.is_merged(&Revision::Head, &Revision::Branch("main".parse().unwrap()), &team)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn an_old_merged_record_is_judged_by_ancestry() {
    let (_dir, git, team) = squash_graph();
    for (branch, expected) in [("main", true), ("old-base", true), ("item", false)] {
        assert_eq!(
            git.is_merged(
                &Revision::Branch(branch.parse().unwrap()),
                &Revision::Branch("main".parse().unwrap()),
                &team
            )
            .await
            .unwrap(),
            expected
        );
    }
}

#[tokio::test]
async fn absent_foreign_and_stale_receipts_do_not_prove_a_merge() {
    let (dir, git, team) = squash_graph();
    let known = with_squash_receipt(&git, &team, true).await;
    let tip = Revision::Branch("item".parse().unwrap());
    let base = Revision::Branch("main".parse().unwrap());
    // Evidence from another team is deliberately not supplied to this team's check.
    assert_ne!(known.rounds()[0].merge_receipt(), None);
    let mut foreign = serde_json::to_value(&team).unwrap();
    foreign["id"] = serde_json::json!("team-20261111-193000-z9y8");
    let foreign = serde_json::from_value(foreign).unwrap();
    assert!(!git.is_merged(&tip, &base, &foreign).await.unwrap());
    let mut missing = serde_json::to_value(&known).unwrap();
    missing["rounds"][0]["merge_receipt"]
        .as_object_mut()
        .unwrap()
        .remove("commit");
    let missing = serde_json::from_value(missing).unwrap();
    assert!(!git.is_merged(&tip, &base, &missing).await.unwrap());
    assert!(
        !git.is_merged(&tip, &Revision::Branch("old-base".parse().unwrap()), &known)
            .await
            .unwrap()
    );
    raw(dir.path(), &["switch", "-qc", "unrelated", "old-base"]).unwrap();
    raw(dir.path(), &["commit", "--allow-empty", "-qm", "Unrelated"]).unwrap();
    assert!(!git.is_merged(&Revision::Head, &base, &known).await.unwrap());
}

#[tokio::test]
async fn unreadable_merge_evidence_returns_its_git_error() {
    let (_dir, git, team) = squash_graph();
    let team = with_squash_receipt(&git, &team, false).await;
    assert!(matches!(
        git.is_merged(
            &Revision::Branch("missing".parse().unwrap()),
            &Revision::Branch("main".parse().unwrap()),
            &team
        )
        .await,
        Err(GitError::Failed { .. })
    ));
}

#[tokio::test]
async fn delivery_accepts_a_recorded_squash_but_keeps_checkout_safeguards() {
    let (dir, git, team) = squash_graph();
    let team = with_squash_receipt(&git, &team, true).await;
    let item = "item".parse().unwrap();
    let pr: agent_core::ids::BranchName = "main".parse().unwrap();
    let base = Revision::Branch(pr.clone());
    raw(dir.path(), &["switch", "-q", "item"]).unwrap();
    assert!(matches!(
        git.verify_delivery_for_team(&item, &pr, &base, &team).await,
        Ok(())
    ));
    std::fs::write(dir.path().join("dirty.txt"), "uncommitted").unwrap();
    assert!(matches!(
        git.verify_delivery_for_team(&item, &pr, &base, &team).await,
        Err(DeliveryGitError::Dirty)
    ));
    raw(dir.path(), &["clean", "-fdq"]).unwrap();
    raw(dir.path(), &["commit", "--allow-empty", "-qm", "Later work"]).unwrap();
    assert!(matches!(
        git.verify_delivery_for_team(&item, &pr, &base, &team).await,
        Err(DeliveryGitError::OwnCommits)
    ));
    raw(dir.path(), &["switch", "-q", "main"]).unwrap();
    assert!(matches!(
        git.verify_delivery_for_team(&item, &pr, &base, &team).await,
        Err(DeliveryGitError::Checkout)
    ));
}

/// A Git handle over `dir` whose wrapper records every invocation in `log`.
fn counting_git(dir: &Path, log: &Path) -> (tempfile::TempDir, Git) {
    use std::os::unix::fs::PermissionsExt;
    let wrapper = tempfile::tempdir().unwrap();
    let program = wrapper.path().join("git");
    let real = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    assert!(real.status.success());
    let real = String::from_utf8(real.stdout).unwrap();
    let real = real.trim();
    std::fs::write(
        &program,
        format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$GIT_CALL_LOG\"\nexec '{real}' \"$@\"\n"),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    let git = Git::new(
        dir.to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
    )
    .with_env("GIT_CONFIG_GLOBAL".parse().unwrap(), "/dev/null")
    .with_env("GIT_CONFIG_NOSYSTEM".parse().unwrap(), "1")
    .with_env(
        "PATH".parse().unwrap(),
        format!("{}:{path}", wrapper.path().to_str().unwrap()),
    )
    .with_env("GIT_CALL_LOG".parse().unwrap(), log.to_str().unwrap());
    (wrapper, git)
}

#[tokio::test]
async fn duplicate_item_and_round_receipts_run_each_git_check_once() {
    let (dir, git, legacy) = squash_graph();
    let with_item = with_squash_receipt(&git, &legacy, false).await;
    let mut duplicated = serde_json::to_value(&with_item).unwrap();
    let completion = duplicated["items"][1]["phase"]["completion"].clone();
    duplicated["rounds"][0]["merge_receipt"] = serde_json::json!({
        "pr": completion["pr"],
        "head": completion["merged_head"],
        "commit": completion["merge_commit"],
    });
    let duplicated: agent_core::state::Team = serde_json::from_value(duplicated).unwrap();
    raw(dir.path(), &["switch", "-qc", "unmerged", "old-base"]).unwrap();
    raw(dir.path(), &["commit", "--allow-empty", "-qm", "Unmerged work"]).unwrap();
    let log = dir.path().join("git-calls.log");
    let (_wrapper, counted) = counting_git(dir.path(), &log);
    assert!(
        !counted
            .is_merged(
                &Revision::Head,
                &Revision::Branch("main".parse().unwrap()),
                &duplicated
            )
            .await
            .unwrap()
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    let calls: Vec<_> = calls.lines().collect();
    assert_eq!(calls.len(), 5, "{calls:?}");
}

#[tokio::test]
async fn unavailable_receipt_objects_do_not_block_later_merge_evidence() {
    let (dir, git, legacy) = squash_graph();
    let known = with_squash_receipt(&git, &legacy, true).await;
    let tip = Revision::Branch("item".parse().unwrap());
    let base = Revision::Branch("main".parse().unwrap());
    raw(dir.path(), &["switch", "-qc", "unmerged", "old-base"]).unwrap();
    raw(dir.path(), &["commit", "--allow-empty", "-qm", "Unmerged work"]).unwrap();
    for field in ["head", "commit"] {
        let mut missing = serde_json::to_value(&known).unwrap();
        missing["rounds"][0]["merge_receipt"][field] = serde_json::json!("f".repeat(40));
        let missing: agent_core::state::Team = serde_json::from_value(missing).unwrap();
        let found = git.is_merged(&Revision::Head, &base, &missing).await;
        assert!(matches!(found, Ok(false)), "{field}: {found:?}");
        let found = git.is_merged(&tip, &base, &missing).await;
        assert!(matches!(found, Ok(false)), "{field}: {found:?}");
        let later = with_squash_receipt(&git, &missing, false).await;
        let found = git.is_merged(&tip, &base, &later).await;
        assert!(matches!(found, Ok(true)), "{field}: {found:?}");
        let found = git.is_merged(&Revision::Head, &base, &later).await;
        assert!(matches!(found, Ok(false)), "{field}: {found:?}");
    }
}
