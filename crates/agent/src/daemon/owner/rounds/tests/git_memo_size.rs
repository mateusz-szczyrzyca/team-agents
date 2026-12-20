//! The size of a pull request is remembered for the base tip it was counted from: a base that moves into the pull
//! request's history while its head stays is counted anew.
use std::str::FromStr;
use std::sync::Arc;

use agent_core::config::AbsolutePath;
use agent_core::repo_path::PathPatterns;
use agent_core::state::CommitId;
use agent_runtime::git::{CommitIdentity, Git, Revision};
use agent_runtime::settings::Settings;

use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::daemon::owner::rounds::rig::git;

/// Writes `extra` into the `[repos.team-agents]` table of the daemon's configuration.
fn configure_repo(daemon: &Daemon, extra: &str) {
    let path = daemon.config_file();
    let text = std::fs::read_to_string(&path).unwrap();
    let text = text.replace("[repos.team-agents]\n", &format!("[repos.team-agents]\n{extra}\n"));
    std::fs::write(&path, text).unwrap();
}

/// A repository with an initial commit and a second commit adding `files`, each with `lines` lines.
fn tree_with_changes(files: &[(&str, usize)]) -> (tempfile::TempDir, Git, CommitId, CommitId) {
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path();
    git(tree, &["init", "-q", "-b", "main"]);
    std::fs::write(tree.join("README.md"), "start\n").unwrap();
    git(tree, &["add", "."]);
    git(tree, &["commit", "-q", "-m", "Base"]);
    let base = git(tree, &["rev-parse", "HEAD"]).parse().unwrap();
    for (path, lines) in files {
        let file = tree.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "line\n".repeat(*lines)).unwrap();
    }
    git(tree, &["add", "."]);
    git(tree, &["commit", "-q", "-m", "Changes"]);
    let head = git(tree, &["rev-parse", "HEAD"]).parse().unwrap();
    let handle = Git::new(
        AbsolutePath::from_str(tree.to_str().unwrap()).unwrap(),
        CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
    );
    (dir, handle, base, head)
}

#[tokio::test]
async fn publication_size_with_an_empty_size_exclude_excludes_nothing() {
    let daemon = Daemon::new(&pair_state(), None);
    configure_repo(&daemon, "size_exclude = []");
    let (owner, _sinks) = daemon.bare_owner().await;
    let (_dir, git_of_tree, base, head) = tree_with_changes(&[
        ("docs/a.md", 100),
        ("src/a.rs", 10),
        ("tests/a.rs", 7),
        ("Cargo.lock", 9),
    ]);
    let repo = "team-agents".parse().unwrap();
    let tests = PathPatterns::try_from(Vec::new()).unwrap();

    let size = owner
        .size_of(&repo, &git_of_tree, &Revision::Commit(base), &head, &tests)
        .await
        .unwrap();

    assert_eq!(size, 126);
}

#[tokio::test]
async fn publication_size_of_a_repository_without_config_uses_the_default_size_exclude() {
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let (_dir, git_of_tree, base, head) = tree_with_changes(&[
        ("docs/a.md", 100),
        ("src/a.rs", 10),
        ("tests/a.rs", 7),
        ("Cargo.lock", 9),
    ]);
    let repo = "unconfigured-repo".parse().unwrap();
    let tests = PathPatterns::try_from(Vec::new()).unwrap();

    let size = owner
        .size_of(&repo, &git_of_tree, &Revision::Commit(base), &head, &tests)
        .await
        .unwrap();

    assert_eq!(size, 110);
}

#[tokio::test]
async fn publication_size_is_recounted_when_size_exclude_changes_for_the_same_head() {
    let daemon = Daemon::new(&pair_state(), None);
    configure_repo(&daemon, "size_exclude = []");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (_dir, git_of_tree, base, head) = tree_with_changes(&[("docs/a.md", 100), ("src/a.rs", 10)]);
    let repo = "team-agents".parse().unwrap();
    let tests = PathPatterns::try_from(Vec::new()).unwrap();

    let unfiltered = owner
        .size_of(&repo, &git_of_tree, &Revision::Commit(base.clone()), &head, &tests)
        .await
        .unwrap();
    let path = daemon.config_file();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("size_exclude = []", "size_exclude = [\"docs/\"]")).unwrap();
    owner.parts.settings = Arc::new(Settings::load(&daemon.home).await.unwrap());
    let filtered = owner
        .size_of(&repo, &git_of_tree, &Revision::Commit(base), &head, &tests)
        .await
        .unwrap();

    assert_eq!((unfiltered, filtered), (110, 10));
}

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
