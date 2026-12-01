//! The versions of the crates at the tip of the target branch, read with `git show` from a real repository in a
//! temporary directory, isolated from the configuration of the machine.

#[cfg(test)]
mod git_target_versions {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::decide::checks::TargetVersion;
    use agent_core::decide::checks::versions::package_version;
    use agent_core::ids::BranchName;
    use agent_core::repo_path::RepoPath;
    use agent_runtime::git::{CommitIdentity, Git, Revision};

    /// Runs real git for the setup of a test and returns its output without the last line break.
    fn raw(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end_matches('\n')
            .to_owned()
    }

    fn path(text: &str) -> RepoPath {
        text.parse().unwrap()
    }

    /// Writes `text` to `name` (with its directories) in `repo`.
    fn write(repo: &Path, name: &str, text: &str) {
        let file = repo.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    /// Commits everything that changed in `repo`.
    fn commit_all(repo: &Path) {
        raw(repo, &["add", "-A"]);
        raw(repo, &["commit", "-q", "--allow-empty", "-m", "c"]);
    }

    fn manifest(version: &str) -> String {
        format!("[package]\nname = \"x\"\nversion = \"{version}\"\n")
    }

    fn handle(dir: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(dir.to_str().unwrap()).unwrap(),
            CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
        )
    }

    /// A repository on `main` in a temporary directory.
    fn repository() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir(&repo).unwrap();
        raw(&repo, &["init", "-q", "-b", "main"]);
        (tmp, repo)
    }

    #[tokio::test]
    async fn the_versions_are_read_at_the_tip_of_the_remote_target_branch() {
        let (_tmp, repo) = repository();
        write(&repo, "crates/a/Cargo.toml", &manifest("0.5.0"));
        write(&repo, "crates/b/src/lib.rs", "b\n");
        commit_all(&repo);
        write(&repo, "crates/a/Cargo.toml", &manifest("0.6.0"));
        commit_all(&repo);
        raw(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        write(&repo, "crates/a/Cargo.toml", &manifest("0.9.0"));
        commit_all(&repo);
        let target = Revision::RemoteBranch(BranchName::from_str("main").unwrap());

        let found = handle(&repo)
            .target_versions(&target, &[path("crates/a"), path("crates/b")])
            .await
            .unwrap();

        assert_eq!(
            found,
            [
                TargetVersion {
                    dir: path("crates/a"),
                    version: package_version(&manifest("0.6.0")),
                },
                TargetVersion {
                    dir: path("crates/b"),
                    version: None,
                },
            ]
        );
    }
}
