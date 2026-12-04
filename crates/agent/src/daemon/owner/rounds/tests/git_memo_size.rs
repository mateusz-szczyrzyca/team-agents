//! The size of a pull request is remembered for the base tip it was counted from: a base that moves into the pull
//! request's history while its head stays is counted anew.
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::repo_path::PathPatterns;
use agent_runtime::git::{CommitIdentity, Git, Revision};

use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::daemon::owner::rounds::rig::git;

#[tokio::test]
async fn the_size_is_counted_anew_when_the_base_moves_and_the_head_stays() {
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path();
    git(tree, &["init", "-q", "-b", "main"]);
    std::fs::write(tree.join("lib.rs"), "fn start() {}\n").unwrap();
    git(tree, &["add", "."]);
    git(tree, &["commit", "-q", "-m", "Base"]);
    let base = git(tree, &["rev-parse", "HEAD"]);
    std::fs::write(tree.join("lib.rs"), "fn start() {}\nfn one() {}\nfn two() {}\n").unwrap();
    git(tree, &["commit", "-q", "-a", "-m", "Two lines"]);
    let middle = git(tree, &["rev-parse", "HEAD"]);
    std::fs::write(
        tree.join("lib.rs"),
        "fn start() {}\nfn one() {}\nfn two() {}\nfn three() {}\nfn four() {}\nfn five() {}\n",
    )
    .unwrap();
    git(tree, &["commit", "-q", "-a", "-m", "Three lines"]);
    let head = git(tree, &["rev-parse", "HEAD"]).parse().unwrap();
    let git_of_tree = Git::new(
        AbsolutePath::from_str(tree.to_str().unwrap()).unwrap(),
        CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
    );
    let repo = "team-agents".parse().unwrap();
    let main = Revision::RemoteBranch("main".parse().unwrap());
    let tests = PathPatterns::try_from(Vec::new()).unwrap();

    git(tree, &["update-ref", "refs/remotes/origin/main", &base]);
    let from_base = owner.size_of(&repo, &git_of_tree, &main, &head, &tests).await.unwrap();
    git(tree, &["update-ref", "refs/remotes/origin/main", &middle]);
    let from_middle = owner.size_of(&repo, &git_of_tree, &main, &head, &tests).await.unwrap();

    assert_eq!((from_base, from_middle), (5, 3));
}
