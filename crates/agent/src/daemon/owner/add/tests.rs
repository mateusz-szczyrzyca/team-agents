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

#[tokio::test]
async fn failed_worktree_creation_reports_both_add_failure_and_failed_branch_inspection() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let wrapper_dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let path = dir.path().join("task");
    let real_git = String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_owned();

    let wrapper_script = wrapper_dir.path().join("git");
    std::fs::write(
        &wrapper_script,
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "$*" =~ "worktree add" ]]; then
    mkdir -p "{target}"
    touch "{marker}"
    echo "injected worktree add failure" >&2
    exit 128
fi
if [[ "$*" =~ "worktree remove" ]]; then
    echo "injected worktree removal failure" >&2
    exit 128
fi
if [[ -f "{marker}" && "$*" =~ "rev-parse" ]]; then
    echo "injected branch tip failure" >&2
    exit 128
fi
exec "{real_git}" "$@"
"#,
            target = path.display(),
            marker = marker.display(),
            real_git = real_git,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = format!("{}:{}", wrapper_dir.path().display(), std::env::var("PATH").unwrap());
    let git = repository(dir.path()).with_env("PATH".parse().unwrap(), path_env);

    let worktree = path.to_str().unwrap().parse().unwrap();
    let branch: BranchName = "member".parse().unwrap();
    let failure = create_worktree(&git, &worktree, &branch, "main".parse().unwrap())
        .await
        .unwrap_err();

    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(
        failure.message.contains("injected worktree add failure"),
        "expected original add failure in: {}",
        failure.message
    );
    assert!(
        failure.message.contains("cleanup incomplete"),
        "expected cleanup incomplete in: {}",
        failure.message
    );
    assert!(
        failure.message.contains("worktree") && failure.message.contains("injected worktree removal failure"),
        "expected worktree removal failure in: {}",
        failure.message
    );
    assert!(
        failure.message.contains("branch member:") && failure.message.contains("injected branch tip failure"),
        "expected branch inspection failure in: {}",
        failure.message
    );
}

#[test]
fn waiting_member_sets_idle_for_an_item() {
    use agent_core::state::IdleCause;
    use agent_core::status::TaskStatus;

    let member = waiting_member(crate::fixtures::task(9), crate::fixtures::normal("claude-9")).unwrap();
    assert_eq!(member.status(), TaskStatus::Waiting);
    assert_eq!(member.idle(), Some(IdleCause::ForAnItem));
}
