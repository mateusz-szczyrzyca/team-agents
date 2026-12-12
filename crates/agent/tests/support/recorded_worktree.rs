//! Daemon fixture checkouts created and recorded through the production Git APIs.

use std::path::Path;
use std::process::Command;

use agent_core::config::AbsolutePath;
use agent_runtime::git::{CommitIdentity, Git, Revision, WorktreeBranch, identity};
use agent_runtime::store::Home;

/// Creates a linked checkout on `main`, with one README commit and its protected identity.
pub(crate) fn create(home: &Home, worktree: &Path, readme: &str) {
    if worktree.join(".git").exists() {
        return;
    }
    let source = home
        .root()
        .join("fixture-repositories")
        .join(worktree.file_name().unwrap());
    std::fs::create_dir_all(&source).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(&source)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-q", "-b", "fixture-source"]);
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
                                branch: "main".parse().unwrap(),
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
