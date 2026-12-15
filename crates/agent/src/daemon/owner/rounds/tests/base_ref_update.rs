//! An approved item's base update checks the remote before repairing the local cache.
use super::*;

#[tokio::test]
async fn base_update_repairs_and_reports_a_moved_cache_before_merging_the_remote_commit() {
    let (rig, teams) = approved_pair(true, false).await;
    let mut stepped = stepped(&rig).await;
    stepped.owner.refresh_merge_queue();
    let team = &teams[0];
    let number = *stepped.owner.watch.merge_queue.values().next().unwrap();
    let pr = stepped
        .owner
        .approved_pull_requests(team)
        .into_iter()
        .find(|(pr, _)| pr.number == number)
        .unwrap()
        .0;
    let publisher = stepped.owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let old = super::super::rig::git(&tree, &["rev-parse", "HEAD"]);
    std::fs::write(rig.repo.join("new-base.txt"), "remote base\n").unwrap();
    super::super::rig::git(&rig.repo, &["add", "new-base.txt"]);
    super::super::rig::git(&rig.repo, &["commit", "-qm", "Move remote base"]);
    super::super::rig::git(&rig.repo, &["push", "-q", "origin", "HEAD:main"]);
    let remote = super::super::rig::git(&rig.repo, &["rev-parse", "HEAD"]);
    super::super::rig::git(&tree, &["update-ref", "refs/remotes/origin/main", &old]);
    let layer = HistoryLayer::new(
        LogLevel::Info,
        stepped.owner.parts.clock.clone(),
        Secrets::default(),
        Some(stepped.owner.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    merge_look(&mut stepped.owner, &teams)
        .with_subscriber(dispatch)
        .await
        .unwrap();
    assert_eq!(
        super::super::rig::git(&tree, &["show", "-s", "--format=%P", "HEAD"]),
        format!("{old} {remote}")
    );
    assert_eq!(
        super::super::rig::git(&tree, &["rev-parse", "refs/remotes/origin/main"]),
        remote
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let warnings: Vec<_> = logs
        .iter()
        .filter(|row| row.event().as_str() == "base_ref_moved")
        .collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].fields()["found"], old);
    assert_eq!(warnings[0].fields()["remote"], remote);
}

/// A cache that is only behind the server after a merge elsewhere is updated without blaming any run (#894).
#[tokio::test]
async fn base_update_advances_a_cache_that_is_only_behind_without_a_warning() {
    let (rig, teams) = approved_pair(true, false).await;
    let mut stepped = stepped(&rig).await;
    stepped.owner.refresh_merge_queue();
    let team = &teams[0];
    let number = *stepped.owner.watch.merge_queue.values().next().unwrap();
    let pr = stepped
        .owner
        .approved_pull_requests(team)
        .into_iter()
        .find(|(pr, _)| pr.number == number)
        .unwrap()
        .0;
    let publisher = stepped.owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let behind = super::super::rig::git(&rig.repo, &["rev-parse", "HEAD"]);
    std::fs::write(rig.repo.join("new-base.txt"), "remote base\n").unwrap();
    super::super::rig::git(&rig.repo, &["add", "new-base.txt"]);
    super::super::rig::git(&rig.repo, &["commit", "-qm", "Merge elsewhere"]);
    super::super::rig::git(&rig.repo, &["push", "-q", "origin", "HEAD:main"]);
    let remote = super::super::rig::git(&rig.repo, &["rev-parse", "HEAD"]);
    super::super::rig::git(&tree, &["update-ref", "refs/remotes/origin/main", &behind]);
    let layer = HistoryLayer::new(
        LogLevel::Info,
        stepped.owner.parts.clock.clone(),
        Secrets::default(),
        Some(stepped.owner.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    merge_look(&mut stepped.owner, &teams)
        .with_subscriber(dispatch)
        .await
        .unwrap();
    assert_eq!(
        super::super::rig::git(&tree, &["rev-parse", "refs/remotes/origin/main"]),
        remote
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(
        logs.iter().all(|row| row.event().as_str() != "base_ref_moved"),
        "a cache only behind the server is not a moved cache"
    );
}
