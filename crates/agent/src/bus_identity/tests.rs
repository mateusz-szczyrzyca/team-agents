use super::*;
use crate::commands::board_done_check::trusted::AdapterError;
use agent_runtime::git::trusted::BoundaryIssue;
use std::fs;
use std::process::Command;
use tempfile::TempDir;

fn created() -> (TempDir, Home, std::path::PathBuf) {
    let root = TempDir::new().unwrap();
    let home = Home::new(&root.path().join("home").to_str().unwrap().parse().unwrap());
    let repo = root.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--allow-empty",
        "-qm",
        "initial",
    ]);
    let worktree = home.worktrees_dir().join("repo/task-test");
    fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    git(&["worktree", "add", "-qb", "task", worktree.to_str().unwrap()]);
    (root, home, worktree)
}

#[tokio::test]
async fn creation_record_survives_restart_and_supplies_the_exact_head_adapter() {
    let (_root, home, worktree) = created();
    capture(&home, &worktree).unwrap();
    let reader = load(&home, &worktree).unwrap();
    let mut output = Vec::new();
    crate::commands::board_done_check::trusted::head_adapter(
        &reader,
        &worktree,
        &["rev-parse".into(), "--verify".into(), "HEAD^{commit}".into()],
        &mut output,
    )
    .await
    .unwrap();
    assert_eq!(output.len(), 41);
    let Err(AdapterError::Arguments) = crate::commands::board_done_check::trusted::head_adapter(
        &reader,
        &worktree,
        &["config".into(), "core.fsmonitor".into()],
        &mut output,
    )
    .await
    else {
        panic!("an unsupported Git query was accepted");
    };
}

#[tokio::test]
async fn capture_and_load_succeed_through_a_symlinked_home() {
    let (root, home, worktree) = created();
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(home.root(), &alias).unwrap();
    let aliased_home = Home::new(&alias.to_str().unwrap().parse().unwrap());
    let aliased_worktree = alias.join(worktree.strip_prefix(home.root()).unwrap());
    capture(&aliased_home, &aliased_worktree).unwrap();
    let reader = load(&aliased_home, &aliased_worktree).unwrap();
    let mut output = Vec::new();
    crate::commands::board_done_check::trusted::head_adapter(
        &reader,
        &aliased_worktree,
        &["rev-parse".into(), "--verify".into(), "HEAD^{commit}".into()],
        &mut output,
    )
    .await
    .unwrap();
    assert_eq!(output.len(), 41);
}

#[test]
fn missing_record_is_never_inferred_from_the_pointer() {
    let (_root, home, worktree) = created();
    let Err(IdentityError::File(error)) = load(&home, &worktree) else {
        panic!("a missing record was accepted")
    };
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}

#[test]
fn pointer_replacement_after_creation_is_refused() {
    let (root, home, worktree) = created();
    capture(&home, &worktree).unwrap();
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", root.path().join("repo/.git").display()),
    )
    .unwrap();
    let Err(IdentityError::Boundary(BoundaryError::Refused {
        issue: BoundaryIssue::WrongTarget,
        ..
    })) = load(&home, &worktree)
    else {
        panic!("a replaced pointer was accepted")
    };
}

#[test]
fn exact_git_query_is_registered_as_a_hidden_command() {
    let Ok(_) = crate::parse_invocation(["agent", "rev-parse", "--verify", "HEAD^{commit}"]) else {
        panic!("the hidden exact Git command was refused");
    };
}

#[tokio::test]
async fn board_check_refuses_a_replaced_creation_pointer() {
    let (root, home, worktree) = created();
    let task: agent_core::ids::TaskId = "task-20261210-000000-test".parse().unwrap();
    let renamed = worktree.with_file_name(task.as_str());
    fs::rename(&worktree, &renamed).unwrap();
    let worktree = renamed;
    fs::create_dir_all(home.task_dir(&task)).unwrap();
    capture(&home, &worktree).unwrap();
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", root.path().join("repo/.git").display()),
    )
    .unwrap();
    let answer = crate::commands::board_done_check::answer(&home, task.as_str(), true)
        .await
        .unwrap();
    assert!(
        matches!(answer, crate::commands::board_done_check::Answer::No(ref line) if line.contains("recorded")),
        "{answer:?}"
    );
}

#[tokio::test]
async fn a_creation_record_does_not_change_the_answer_outside_the_hosted_bus() {
    let (_root, home, worktree) = created();
    let task: agent_core::ids::TaskId = "task-20261210-000001-test".parse().unwrap();
    let renamed = worktree.with_file_name(task.as_str());
    fs::rename(&worktree, &renamed).unwrap();
    let worktree = renamed;
    fs::create_dir_all(home.task_dir(&task)).unwrap();
    let before = crate::commands::board_done_check::answer(&home, task.as_str(), false)
        .await
        .unwrap();
    capture(&home, &worktree).unwrap();
    let after = crate::commands::board_done_check::answer(&home, task.as_str(), false)
        .await
        .unwrap();
    assert_eq!(before, after);
}
