//! Credential isolation through the worker-request check starter and verification checkout.

use super::{a_matching_pending, checked, git};
use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::fixtures::{repo, task};
use agent_core::decide::worker_result::CheckOutcome;
use std::os::unix::fs::PermissionsExt;

#[tokio::test]
async fn worker_request_checks_apply_github_access() {
    // Each child owns its inherited environment; no process-global mutation races other tests.
    let Ok(case) = std::env::var("WORKER_ACCESS_TEST_CASE") else {
        for case in ["none-inherited", "none-configured", "read"] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "daemon::owner::worker_result::tests::github_access::worker_request_checks_apply_github_access",
                    "--nocapture",
                ])
                .env("WORKER_ACCESS_TEST_CASE", case)
                .env("GH_TOKEN", "inherited-write")
                .env("GITHUB_TOKEN", "inherited-write")
                .env("GIT_CONFIG_PARAMETERS", "'credential.helper=!printf inherited-write'")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{case}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    };

    let daemon = Daemon::new(&pair_state(), None);
    let access = if case == "read" { "read" } else { "none" };
    daemon.append_config(&format!("\n[github]\nagent_access = \"{access}\"\n"));
    let mut secrets = "github_read_token = \"worker-read\"\n".to_owned();
    if case != "none-inherited" {
        secrets.push_str("[agent_env]\nGH_TOKEN = \"configured-write\"\nGITHUB_TOKEN = \"configured-write\"\n");
    }
    std::fs::write(daemon.home.secrets_file(), secrets).unwrap();
    std::fs::set_permissions(daemon.home.secrets_file(), std::fs::Permissions::from_mode(0o600)).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worktree = daemon.home.worktree_dir(&repo(), &task(2));
    crate::recorded_worktree::create(&daemon.home, &worktree, "fixture\n");
    let head = git(&worktree, &["rev-parse", "HEAD"]).trim().to_owned();
    let task_dir = daemon.home.task_dir(&task(2));
    let gh_dir = task_dir.join("gh-empty");
    std::fs::create_dir_all(&gh_dir).unwrap();
    std::fs::write(gh_dir.join("hosts.yml"), "stored-login\n").unwrap();
    let mut captured = checked(&[], &[], None);
    captured.head = Some(head);
    let expected = if access == "read" { "worker-read" } else { "unset" };
    let command = format!(
        "/bin/sh -c 'test \"${{GH_TOKEN-unset}}\" = {expected} && test \"${{GITHUB_TOKEN-unset}}\" = {expected} && test -z \"${{GIT_CONFIG_PARAMETERS+x}}\" && test -d \"$GH_CONFIG_DIR\" && test ! -e \"$GH_CONFIG_DIR/hosts.yml\" && printf \"helpers\\n\" && git config --get-all credential.helper && printf \"end\\n\"'"
    );
    owner.start_request_check(
        &task_dir,
        a_matching_pending(),
        captured,
        "1.1".parse().unwrap(),
        command,
        None,
    );
    let (_, found) = owner.request_checks.join_next_with_id().await.unwrap().unwrap();
    assert_eq!(found.outcome, CheckOutcome::Passed, "{case}: {found:?}");
    let lines: Vec<_> = found.tail.lines().collect();
    assert_eq!(lines.first(), Some(&"helpers"), "{found:?}");
    assert_eq!(lines.last(), Some(&"end"), "{found:?}");
    let helpers = &lines[1..lines.len() - 1];
    assert_eq!(helpers.first(), Some(&""), "helper reset: {found:?}");
    if access == "read" {
        assert_eq!(helpers.len(), 2, "only the reset and read helper: {found:?}");
        assert!(helpers[1].contains("$GH_TOKEN"), "read helper: {found:?}");
    } else {
        assert_eq!(helpers.len(), 1, "only the helper reset: {found:?}");
    }
}
