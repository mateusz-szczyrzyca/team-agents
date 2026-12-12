//! Daemon fixture checkouts created and recorded through the production Git APIs.

use std::path::Path;
use std::process::Command;

use agent_core::config::AbsolutePath;
use agent_runtime::git::{CommitIdentity, Git, Revision, WorktreeBranch, identity};
use agent_runtime::store::Home;

/// Branch name for the backing source repo of non-round fixtures; not `main` so scenarios without `main` open no round.
const FIXTURE_SOURCE_BRANCH: &str = "fixture-source";

/// Branch name for non-round daemon scenarios so `activate_assignment` does not open a round.
pub(crate) const FIXTURE_WORK_BRANCH: &str = "fixture-work";

/// Fixed commit timestamp older than the daemon test fake clock (`2026-11-11T19:15:00Z`).
pub(crate) const FIXTURE_COMMIT_DATE: &str = "2026-11-01T00:00:00Z";

const _: (&str, &str, &str) = (FIXTURE_SOURCE_BRANCH, FIXTURE_WORK_BRANCH, FIXTURE_COMMIT_DATE);
const _: fn(&Home, &Path, &str) = create;

/// Creates a linked checkout on `main`, with one README commit dated with the real clock and its protected identity.
pub(crate) fn create(home: &Home, worktree: &Path, readme: &str) {
    create_on_branch(home, worktree, "main", None, readme);
}

/// Creates a linked checkout on `branch` dated `commit_date`, with one README commit and its protected identity.
///
/// `commit_date` of `None` uses the real clock (for real-wall-clock process tests whose idle-team watcher compares
/// commit timestamps against real wall-clock time). Non-round fake-clock daemon scenarios pass [`FIXTURE_WORK_BRANCH`]
/// rather than `main` because these scenarios must not open a round (a test that wants a round asks for one), and pass
/// `Some(FIXTURE_COMMIT_DATE)` so the initial commit predates the daemon test fake clock.
pub(crate) fn create_on_branch(home: &Home, worktree: &Path, branch: &str, commit_date: Option<&str>, readme: &str) {
    if worktree.join(".git").exists() {
        return;
    }
    let source = home
        .root()
        .join("fixture-repositories")
        .join(worktree.file_name().unwrap());
    std::fs::create_dir_all(&source).unwrap();
    let git = |args: &[&str]| {
        let mut command = Command::new("/usr/bin/git");
        command.arg("-C").arg(&source);
        if let Some(date) = commit_date {
            command.env("GIT_AUTHOR_DATE", date).env("GIT_COMMITTER_DATE", date);
        }
        let output = command.args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-q", "-b", FIXTURE_SOURCE_BRANCH]);
    std::fs::write(source.join("README.md"), readme).unwrap();
    git(&["add", "README.md"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "-m",
        "First",
    ]);
    let source: AbsolutePath = source.to_str().unwrap().parse().unwrap();
    let checkout: AbsolutePath = worktree.to_str().unwrap().parse().unwrap();
    // These synchronous fixtures are also called from async tests. A joined thread owns the runtime.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        Git::new(
                            source,
                            CommitIdentity::new("Test".into(), "test@example.com".into(), None),
                        )
                        .worktree_add(
                            &checkout,
                            &WorktreeBranch::New {
                                branch: branch.parse().unwrap(),
                                start: Revision::Head,
                            },
                        )
                        .await
                        .unwrap();
                    });
            })
            .join()
            .unwrap();
    });
    identity::capture(home, worktree).unwrap();
}
