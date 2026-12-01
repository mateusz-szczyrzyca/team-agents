//! How many commits a branch has that its base does not, counted by a real git in a temporary directory, isolated from
//! the configuration of the machine.

#[cfg(test)]
mod git_commits_ahead {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::ids::BranchName;
    use agent_runtime::git::{CommitIdentity, Git, GitError, Revision};

    /// Runs real git for the setup of a test.
    fn raw(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Committer")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }

    fn handle(dir: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(dir.to_str().unwrap()).unwrap(),
            CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
        )
    }

    fn branch(name: &str) -> Revision {
        Revision::Branch(BranchName::from_str(name).unwrap())
    }

    /// A repository with one commit on `main`, and the branch `work` with `commits` more.
    fn repository(commits: usize) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir(&repo).unwrap();
        raw(&repo, &["init", "-q", "-b", "main"]);
        raw(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        raw(&repo, &["switch", "-q", "-c", "work"]);
        for number in 0..commits {
            raw(
                &repo,
                &["commit", "-q", "--allow-empty", "-m", &format!("Work {number}")],
            );
        }
        (tmp, repo)
    }

    // Rule: the commits of the branch that the base does not have are counted.
    #[tokio::test]
    async fn the_commits_of_the_branch_past_the_base_are_counted() {
        let (_tmp, repo) = repository(2);

        let count = handle(&repo)
            .commits_ahead(&branch("main"), &branch("work"))
            .await
            .unwrap();

        assert_eq!(count, 2);
    }

    // Rule: a branch at its base is ahead by nothing.
    #[tokio::test]
    async fn a_branch_at_its_base_is_ahead_by_nothing() {
        let (_tmp, repo) = repository(0);

        let count = handle(&repo)
            .commits_ahead(&branch("main"), &branch("work"))
            .await
            .unwrap();

        assert_eq!(count, 0);
    }

    // Rule: commits that the base has and the branch does not are not counted.
    #[tokio::test]
    async fn commits_only_the_base_has_are_not_counted() {
        let (_tmp, repo) = repository(1);
        raw(&repo, &["switch", "-q", "main"]);
        raw(&repo, &["commit", "-q", "--allow-empty", "-m", "Merged elsewhere"]);

        let count = handle(&repo)
            .commits_ahead(&branch("main"), &branch("work"))
            .await
            .unwrap();

        assert_eq!(count, 1);
    }

    // Rule: a branch the repository does not have is an error, not a count of nothing.
    #[tokio::test]
    async fn a_branch_the_repository_does_not_have_is_refused() {
        let (_tmp, repo) = repository(1);

        let result = handle(&repo).commits_ahead(&branch("main"), &branch("gone")).await;

        assert!(matches!(result, Err(GitError::Failed { .. })), "{result:?}");
    }
}
