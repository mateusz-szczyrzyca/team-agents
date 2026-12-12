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
