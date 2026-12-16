//! Regression coverage for disposable check directory allocation.
use super::*;

#[tokio::test]
async fn a_checkout_skips_a_directory_left_by_the_same_pid() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("source");
    std::fs::create_dir(&source).unwrap();
    for args in [vec!["init", "-q"], vec!["commit", "--allow-empty", "-qm", "Initial"]] {
        let output = std::process::Command::new("git")
            .current_dir(&source)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let source = absolute(&source).unwrap();
    let head = git_at(source.clone()).rev_parse(&Revision::Head).await.unwrap();
    let home = absolute(scratch.path()).unwrap();
    let task: TaskId = "task-20261211-002641-dh30".parse().unwrap();
    let stale = scratch
        .path()
        .join("verify")
        .join(task.as_str())
        .join(format!("check-{}-0", std::process::id()));
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("keep"), "stale").unwrap();
    let config = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\nsandbox=false\n",
    )
    .unwrap();
    let settings = CheckoutSettings::new(*config.verify(), &scratch.path().join("lock"), &home).unwrap();
    let checkout = checkout_of_commit(&settings, &task, source.as_path(), &head)
        .await
        .expect("stale directory must not prevent a new check");
    assert_ne!(checkout.directory().as_path(), stale);
    close_checkout(checkout).await;
    assert_eq!(std::fs::read_to_string(stale.join("keep")).unwrap(), "stale");
}

#[tokio::test]
async fn plan_checkouts_report_the_injected_unavailable_sandbox_without_creating_directories() {
    use agent_runtime::sandbox::{KernelSupport, SandboxUnavailableError};
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("source");
    std::fs::create_dir(&source).unwrap();
    for args in [vec!["init", "-q"], vec!["commit", "--allow-empty", "-qm", "Initial"]] {
        let output = std::process::Command::new("git")
            .current_dir(&source)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let source = absolute(&source).unwrap();
    let home = absolute(scratch.path()).unwrap();
    let config =
        agent_core::config::Config::from_toml_str("[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n").unwrap();
    let task: TaskId = "task-20261211-002641-dh30".parse().unwrap();
    for (support, expected) in [
        (KernelSupport::UnsupportedOs, SandboxUnavailableError::UnsupportedOs),
        (KernelSupport::NoLandlock, SandboxUnavailableError::NoLandlock),
    ] {
        let settings =
            CheckoutSettings::with_support(*config.verify(), &scratch.path().join("lock"), &home, support).unwrap();
        let error = match judge_worktree(&settings, &task, &source, &home).await {
            Ok(checkout) => {
                checkout.close().await;
                panic!("unsupported kernel must refuse verification");
            }
            Err(error) => error,
        };
        assert!(
            matches!(error, JudgedCheckoutError::Checkout { source: VerificationError::SandboxUnavailable { source } } if source == expected),
            "{error:?}"
        );
        assert!(!scratch.path().join("verify").exists());
    }
}

/// A committed repository below `scratch/source`, returned with its absolute path and head.
fn committed_repository(scratch: &Path) -> (AbsolutePath, CommitId) {
    let source = scratch.join("source");
    std::fs::create_dir(&source).unwrap();
    for args in [vec!["init", "-q"], vec!["commit", "--allow-empty", "-qm", "Initial"]] {
        let output = std::process::Command::new("git")
            .current_dir(&source)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let source = absolute(&source).unwrap();
    let head = std::process::Command::new("git")
        .current_dir(source.as_path())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(head.status.success(), "{head:?}");
    let head: CommitId = String::from_utf8(head.stdout).unwrap().trim().parse().unwrap();
    (source, head)
}

#[tokio::test]
async fn checks_of_one_task_share_its_warm_build_directory_outside_verify_of_the_task() {
    let scratch = tempfile::tempdir().unwrap();
    let (source, head) = committed_repository(scratch.path());
    let home = absolute(scratch.path()).unwrap();
    let task: TaskId = "task-20261211-002641-dh30".parse().unwrap();
    let other: TaskId = "task-20261211-002641-dh31".parse().unwrap();
    let config = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\nsandbox=false\n",
    )
    .unwrap();
    let settings = CheckoutSettings::new(*config.verify(), &scratch.path().join("lock"), &home).unwrap();
    let warm = scratch.path().join("verify/check-build").join(task.as_str());

    let first = checkout_of_commit(&settings, &task, source.as_path(), &head)
        .await
        .expect("first check");
    std::fs::write(first.directory().as_path().join("build/target/marker"), "built").unwrap();
    close_checkout(first).await;
    assert!(warm.join("target/marker").is_file());
    assert_eq!(
        std::fs::read_dir(scratch.path().join("verify").join(task.as_str()))
            .unwrap()
            .count(),
        0
    );

    let second = checkout_of_commit(&settings, &task, source.as_path(), &head)
        .await
        .expect("second check");
    assert!(second.directory().as_path().join("build/target/marker").is_file());
    close_checkout(second).await;

    let unrelated = checkout_of_commit(&settings, &other, source.as_path(), &head)
        .await
        .expect("check of another task");
    assert!(!unrelated.directory().as_path().join("build/target/marker").exists());
    close_checkout(unrelated).await;
}
