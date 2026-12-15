//! A remote base cannot be replaced by local history, and unreachable bases fail closed.
use std::path::Path;
use std::process::Command;

use agent_core::state::CommitId;
use agent_runtime::git::{CommitIdentity, Git, Revision};

/// Runs isolated git while constructing the repository.
#[expect(clippy::panic, reason = "Fixture setup failures must abort this test.")]
fn raw(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fake")
        .env("GIT_AUTHOR_EMAIL", "fake@example.com")
        .env("GIT_COMMITTER_NAME", "Fake")
        .env("GIT_COMMITTER_EMAIL", "fake@example.com")
        .output()
        .unwrap_or_else(|error| panic!("run fixture git: {error}"));
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout)
        .unwrap_or_else(|error| panic!("decode fixture git output: {error}"))
        .trim()
        .to_owned()
}

#[tokio::test]
async fn remote_lookup_ignores_poisoned_refs_and_refuses_missing_or_unreachable_bases() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    raw(&repo, &["init", "-q", "-b", "main"]);
    raw(&repo, &["commit", "-q", "--allow-empty", "-m", "Remote base"]);
    let remote: CommitId = raw(&repo, &["rev-parse", "HEAD"]).parse().unwrap();
    let origin = dir.path().join("origin.git");
    raw(
        dir.path(),
        &[
            "clone",
            "-q",
            "--bare",
            repo.to_str().unwrap(),
            origin.to_str().unwrap(),
        ],
    );
    raw(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    raw(&repo, &["commit", "-q", "--allow-empty", "-m", "Chosen by the run"]);
    raw(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let git = Git::new(
        repo.to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Fake".into(), "fake@example.com".into(), None),
    );
    let base = "main".parse().unwrap();
    assert_eq!(git.ls_remote(&base).await.unwrap(), remote);
    git.ls_remote(&"missing".parse().unwrap()).await.unwrap_err();
    let elsewhere = dir.path().join("elsewhere");
    raw(
        dir.path(),
        &["clone", "-q", origin.to_str().unwrap(), elsewhere.to_str().unwrap()],
    );
    raw(&elsewhere, &["commit", "-q", "--allow-empty", "-m", "Remote advanced"]);
    raw(&elsewhere, &["push", "-q", "origin", "main"]);
    let next = git.ls_remote(&base).await.unwrap();
    assert_ne!(next, remote);
    git.rev_parse(&Revision::Commit(next.clone())).await.unwrap_err();
    git.fetch_commit(&next).await.unwrap();
    assert_eq!(git.rev_parse(&Revision::Commit(next.clone())).await.unwrap(), next);
    raw(&repo, &["remote", "set-url", "origin", "/nonexistent/example.git"]);
    git.ls_remote(&base).await.unwrap_err();
    git.rev_parse(&Revision::RemoteBranch(base)).await.unwrap();
}

#[tokio::test]
async fn missing_and_unreachable_remote_bases_report_fetch_failures() {
    use agent_runtime::git::{GitError, GitOperation};
    use agent_runtime::process::ExitReport;

    let dir = tempfile::tempdir().unwrap();
    raw(dir.path(), &["init", "-q", "-b", "main"]);
    raw(dir.path(), &["commit", "-q", "--allow-empty", "-m", "Remote base"]);
    raw(dir.path(), &["remote", "add", "origin", "."]);
    let git = Git::new(
        dir.path().to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Fake".into(), "fake@example.com".into(), None),
    );
    assert!(matches!(
        git.ls_remote(&"missing".parse().unwrap()).await.unwrap_err(),
        GitError::Failed {
            operation: GitOperation::Fetch,
            exit: ExitReport::Exited { code: 2 },
            ..
        }
    ));

    let absent = dir.path().join("absent.git");
    raw(dir.path(), &["remote", "set-url", "origin", absent.to_str().unwrap()]);
    assert!(matches!(
        git.ls_remote(&"main".parse().unwrap()).await.unwrap_err(),
        GitError::Failed {
            operation: GitOperation::Fetch,
            exit: ExitReport::Exited { code: 128 },
            ..
        }
    ));
}
