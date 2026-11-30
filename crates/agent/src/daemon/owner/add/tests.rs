//! Regression checks against real git for partially created member workspaces.

use super::*;
use std::path::Path;
use std::process::Command;

/// Runs git in an isolated fixture repository.
fn git_output(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

/// Makes a repository with a base commit and a runtime git client.
fn repository(dir: &Path) -> Git {
    git_output(dir, &["init", "-b", "main"]);
    git_output(dir, &["commit", "--allow-empty", "-m", "Fixture"]);
    Git::new(
        dir.to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
    )
}

#[tokio::test]
async fn failed_worktree_creation_removes_its_new_branch() {
    let dir = tempfile::tempdir().unwrap();
    let git = repository(dir.path());
    let parent = dir.path().join("blocked");
    std::fs::write(&parent, "keep this file").unwrap();
    let worktree = parent.join("task").to_str().unwrap().parse().unwrap();
    let branches = git_output(dir.path(), &["branch", "--list"]);
    let worktrees = git_output(dir.path(), &["worktree", "list", "--porcelain"]);
    let failure = create_worktree(&git, &worktree, &"member".parse().unwrap(), "main".parse().unwrap())
        .await
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Internal);
    assert_eq!(
        git_output(dir.path(), &["branch", "--list"]),
        branches,
        "failed creation must remove its branch"
    );
    assert_eq!(git_output(dir.path(), &["worktree", "list", "--porcelain"]), worktrees);
    assert_eq!(std::fs::read_to_string(parent).unwrap(), "keep this file");
}

#[tokio::test]
async fn failed_worktree_creation_preserves_a_preexisting_branch() {
    let dir = tempfile::tempdir().unwrap();
    let git = repository(dir.path());
    git_output(dir.path(), &["branch", "member"]);
    let before = git_output(dir.path(), &["show-ref", "--heads"]);
    let path = dir.path().join("task");
    let worktree = path.to_str().unwrap().parse().unwrap();
    let failure = create_worktree(&git, &worktree, &"member".parse().unwrap(), "main".parse().unwrap())
        .await
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Internal);
    assert_eq!(git_output(dir.path(), &["show-ref", "--heads"]), before);
    assert!(!path.exists());
}

#[tokio::test]
async fn failed_worktree_creation_preserves_a_preexisting_directory() {
    let dir = tempfile::tempdir().unwrap();
    let git = repository(dir.path());
    let path = dir.path().join("task");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("keep"), "untouched").unwrap();
    let branches = git_output(dir.path(), &["branch", "--list"]);
    let worktree = path.to_str().unwrap().parse().unwrap();
    let failure = create_worktree(&git, &worktree, &"member".parse().unwrap(), "main".parse().unwrap())
        .await
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Internal);
    assert_eq!(std::fs::read_to_string(path.join("keep")).unwrap(), "untouched");
    assert_eq!(git_output(dir.path(), &["branch", "--list"]), branches);
}
