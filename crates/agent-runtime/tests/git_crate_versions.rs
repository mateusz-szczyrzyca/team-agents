//! The versions of the crates of a range, read with `git show` from real repositories in temporary directories,
//! isolated from the configuration of the machine.

#[cfg(test)]
mod git_crate_versions {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::decide::checks::DirVersions;
    use agent_core::decide::checks::versions::package_version;
    use agent_core::repo_path::RepoPath;
    use agent_core::state::CommitId;
    use agent_runtime::git::{CommitIdentity, Git};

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

    /// Commits everything that changed in `repo` and returns the commit.
    fn commit_all(repo: &Path) -> CommitId {
        raw(repo, &["add", "-A"]);
        raw(repo, &["commit", "-q", "--allow-empty", "-m", "c"]);
        raw(repo, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    fn manifest(version: &str) -> String {
        format!("[package]\nname = \"x\"\nversion = \"{version}\"\n")
    }

    fn version(text: &str) -> agent_core::decide::checks::CrateVersion {
        package_version(&manifest(text)).unwrap()
    }

    fn handle(dir: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(dir.to_str().unwrap()).unwrap(),
            CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
        )
    }

    /// An empty repository on `main` in a temporary directory.
    fn repository() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir(&repo).unwrap();
        raw(&repo, &["init", "-q", "-b", "main"]);
        (tmp, repo)
    }

    #[tokio::test]
    async fn the_versions_of_each_directory_are_read_at_the_base_and_at_the_head() {
        let (_tmp, repo) = repository();
        write(&repo, "crates/a/Cargo.toml", &manifest("0.5.3"));
        write(&repo, "crates/a/src/lib.rs", "a\n");
        write(&repo, "crates/b/src/lib.rs", "b\n");
        write(
            &repo,
            "crates/c/Cargo.toml",
            "[package]\nname = \"c\"\nversion.workspace = true\n",
        );
        let base = commit_all(&repo);
        write(&repo, "crates/a/Cargo.toml", &manifest("0.6.0"));
        write(&repo, "crates/d/Cargo.toml", &manifest("0.1.0"));
        let head = commit_all(&repo);
        let dirs = [path("crates/a"), path("crates/b"), path("crates/c"), path("crates/d")];

        let found = handle(&repo).crate_versions(&base, &head, &dirs).await.unwrap();

        assert_eq!(
            found,
            [
                DirVersions {
                    dir: path("crates/a"),
                    base: Some(version("0.5.3")),
                    head: Some(version("0.6.0"))
                },
                DirVersions {
                    dir: path("crates/b"),
                    base: None,
                    head: None
                },
                DirVersions {
                    dir: path("crates/c"),
                    base: None,
                    head: None
                },
                DirVersions {
                    dir: path("crates/d"),
                    base: None,
                    head: Some(version("0.1.0"))
                },
            ]
        );
    }

    #[tokio::test]
    async fn no_directory_asks_git_for_nothing() {
        let (_tmp, repo) = repository();
        write(&repo, "a.txt", "a\n");
        let head = commit_all(&repo);

        assert_eq!(handle(&repo).crate_versions(&head, &head, &[]).await.unwrap(), []);
    }
}
