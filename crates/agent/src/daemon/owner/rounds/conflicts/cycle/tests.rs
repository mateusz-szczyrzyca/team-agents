//! A conflict cycle resolves its remote base once and retains that exact commit across passes.

use agent_runtime::git::{CommitIdentity, Git};

use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::daemon::owner::rounds::rig::git as raw;
use crate::fixtures::{repo, team_id};

/// Counts top-level Git commands, excluding transport children of fetch and ls-remote.
fn remote_calls(path: &std::path::Path) -> (usize, usize) {
    let records = std::fs::read_to_string(path).unwrap();
    let mut lookups = 0;
    let mut fetches = 0;
    for line in records.lines() {
        let record: serde_json::Value = serde_json::from_str(line).unwrap();
        if record["event"] != "start" {
            continue;
        }
        let args = record["argv"].as_array().unwrap();
        lookups += usize::from(args.iter().any(|arg| arg == "ls-remote"));
        fetches += usize::from(args.iter().any(|arg| arg == "fetch"));
    }
    (lookups, fetches)
}

#[tokio::test]
async fn three_conflict_passes_resolve_and_fetch_the_remote_base_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let checkout = dir.path().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    raw(&checkout, &["init", "-q", "-b", "main"]);
    raw(&checkout, &["commit", "-qm", "Remote base", "--allow-empty"]);
    let remote: agent_core::state::CommitId = raw(&checkout, &["rev-parse", "HEAD"]).parse().unwrap();
    let origin = dir.path().join("origin.git");
    raw(
        dir.path(),
        &[
            "clone",
            "-q",
            "--bare",
            checkout.to_str().unwrap(),
            origin.to_str().unwrap(),
        ],
    );
    raw(&checkout, &["remote", "add", "origin", origin.to_str().unwrap()]);
    let trace = dir.path().join("git.jsonl");
    let git = Git::new(
        checkout.to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Fake".into(), "fake@example.com".into(), None),
    )
    .with_env("GIT_TRACE2_EVENT".parse().unwrap(), trace.to_str().unwrap())
    .with_env("GIT_CONFIG_GLOBAL".parse().unwrap(), "/dev/null")
    .with_env("GIT_CONFIG_NOSYSTEM".parse().unwrap(), "1");
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let cycle = (team_id(0), agent_core::state::PrNumber::new(std::num::NonZeroU32::MIN));
    for _ in 0..3 {
        assert_eq!(
            owner.conflict_base_tip(cycle.clone(), &repo(), &git).await.unwrap(),
            remote
        );
    }
    assert_eq!(remote_calls(&trace), (1, 1));

    // Another run can move the writable tracking ref, and the server can advance between passes.
    raw(&checkout, &["commit", "-qm", "Remote advanced", "--allow-empty"]);
    raw(&checkout, &["push", "-q", "origin", "main"]);
    let next: agent_core::state::CommitId = raw(&checkout, &["rev-parse", "HEAD"]).parse().unwrap();
    raw(&checkout, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    assert_eq!(
        owner.conflict_base_tip(cycle.clone(), &repo(), &git).await.unwrap(),
        remote
    );
    assert_eq!(remote_calls(&trace), (1, 1));

    owner.forget_conflict_base(&cycle.0, cycle.1);
    assert_eq!(owner.conflict_base_tip(cycle, &repo(), &git).await.unwrap(), next);
    assert_eq!(remote_calls(&trace), (2, 2));
}
