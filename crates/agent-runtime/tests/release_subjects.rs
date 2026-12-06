//! The first-parent subjects of a branch, as the harness reads them to find its own release commits, from a real
//! repository in a temporary directory.

#[cfg(test)]
mod release_subjects {
    use std::path::Path;
    use std::process::Command;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::state::CommitId;
    use agent_runtime::git::{CommitIdentity, CommitSubject, Git};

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
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("git prints text")
            .trim_end_matches('\n')
            .to_owned()
    }

    /// The commit `rev` names.
    fn commit(dir: &Path, rev: &str) -> CommitId {
        CommitId::from_str(&raw(dir, &["rev-parse", rev])).expect("a commit id")
    }

    /// A handle on the repository at `dir`.
    fn handle(dir: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(dir.to_str().expect("a UTF-8 path")).expect("an absolute path"),
            CommitIdentity::new("Harness".to_owned(), "harness@example.com".to_owned(), None),
        )
        .without_ambient_config()
    }

    // Rule: the subjects come oldest first, the base itself is left out, and what a merge brought in on its second
    // parent is not listed; the merge is, with its two parents.
    #[tokio::test]
    async fn the_first_parent_subjects_run_oldest_first_and_leave_merged_commits_out() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let repo = tmp.path().canonicalize().expect("a real path");
        raw(&repo, &["init", "-q", "-b", "main"]);
        raw(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = commit(&repo, "HEAD");
        raw(&repo, &["checkout", "-q", "-b", "side"]);
        raw(&repo, &["commit", "-q", "--allow-empty", "-m", "on the side"]);
        raw(&repo, &["checkout", "-q", "main"]);
        raw(
            &repo,
            &["commit", "-q", "--allow-empty", "-m", "Release agent 0.2.0 for #7"],
        );
        let release = commit(&repo, "HEAD");
        raw(&repo, &["merge", "-q", "--no-ff", "-m", "Merge side", "side"]);
        let merge = commit(&repo, "HEAD");

        let found = handle(&repo)
            .subjects_between(&base, &merge)
            .await
            .expect("the subjects are read");

        assert_eq!(
            found,
            [
                CommitSubject {
                    commit: release,
                    parents: 1,
                    subject: "Release agent 0.2.0 for #7".to_owned()
                },
                CommitSubject {
                    commit: merge,
                    parents: 2,
                    subject: "Merge side".to_owned()
                },
            ]
        );
    }

    // Rule: a tip that is the base has no commits after it.
    #[tokio::test]
    async fn the_base_itself_has_no_subjects_after_it() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let repo = tmp.path().canonicalize().expect("a real path");
        raw(&repo, &["init", "-q", "-b", "main"]);
        raw(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = commit(&repo, "HEAD");

        let found = handle(&repo)
            .subjects_between(&base, &base)
            .await
            .expect("the subjects are read");

        assert_eq!(found, []);
    }
}

#[cfg(test)]
mod release_resolved {
    use std::path::Path;
    use std::process::Command;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::decide::foreign_commits::BranchCommit;
    use agent_core::repo_path::RepoPath;
    use agent_core::state::CommitId;
    use agent_runtime::git::{CommitIdentity, Git};

    /// Runs real git for the setup of a test and returns its output without the last line break; a failure is allowed
    /// when `ok` is false (a merge that conflicts).
    fn raw(dir: &Path, args: &[&str], ok: bool) -> String {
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
            .expect("git runs");
        assert!(
            output.status.success() || !ok,
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("git prints text")
            .trim_end_matches('\n')
            .to_owned()
    }

    /// The commit `rev` names.
    fn commit(dir: &Path, rev: &str) -> CommitId {
        CommitId::from_str(&raw(dir, &["rev-parse", rev], true)).expect("a commit id")
    }

    /// The merge at `HEAD` of `dir` as the daemon reads it.
    fn merge_at_head(dir: &Path) -> BranchCommit {
        BranchCommit {
            commit: commit(dir, "HEAD"),
            parents: vec![commit(dir, "HEAD^1"), commit(dir, "HEAD^2")],
        }
    }

    /// A handle on the repository at `dir`.
    fn handle(dir: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(dir.to_str().expect("a UTF-8 path")).expect("an absolute path"),
            CommitIdentity::new("Harness".to_owned(), "harness@example.com".to_owned(), None),
        )
        .without_ambient_config()
    }

    /// A repository whose `main` and `side` both changed `WhatsNew.md` after a common start, with `Other.md` changed on
    /// `side` only; `main` is checked out.
    fn diverged() -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let repo = tmp.path().canonicalize().expect("a real path");
        raw(&repo, &["init", "-q", "-b", "main"], true);
        std::fs::write(repo.join("WhatsNew.md"), "start\n").expect("a file");
        std::fs::write(repo.join("Other.md"), "start\n").expect("a file");
        raw(&repo, &["add", "."], true);
        raw(&repo, &["commit", "-q", "-m", "base"], true);
        raw(&repo, &["checkout", "-q", "-b", "side"], true);
        std::fs::write(repo.join("WhatsNew.md"), "side\n").expect("a file");
        std::fs::write(repo.join("Other.md"), "side\n").expect("a file");
        raw(&repo, &["commit", "-q", "-am", "side"], true);
        raw(&repo, &["checkout", "-q", "main"], true);
        std::fs::write(repo.join("WhatsNew.md"), "main\n").expect("a file");
        raw(&repo, &["commit", "-q", "-am", "main"], true);
        (tmp, repo)
    }

    // Rule: a merge whose conflict the harness resolved differs from git's own merge in the files it resolved, and
    // only in them.
    #[tokio::test]
    async fn a_resolved_conflict_is_the_difference_from_the_merge_of_git() {
        let (_tmp, repo) = diverged();
        raw(&repo, &["merge", "-q", "--no-ff", "-m", "Merge side", "side"], false);
        std::fs::write(repo.join("WhatsNew.md"), "resolved\n").expect("a file");
        raw(&repo, &["add", "WhatsNew.md"], true);
        raw(&repo, &["commit", "-q", "--no-edit"], true);

        let found = handle(&repo)
            .merge_resolved_paths(&merge_at_head(&repo))
            .await
            .expect("the merge is read");

        assert_eq!(found, [RepoPath::try_from("WhatsNew.md".to_owned()).expect("a path")]);
    }

    // Rule: a merge git could make by itself differs in nothing.
    #[tokio::test]
    async fn a_merge_without_conflict_differs_in_nothing() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let repo = tmp.path().canonicalize().expect("a real path");
        raw(&repo, &["init", "-q", "-b", "main"], true);
        std::fs::write(repo.join("a.md"), "start\n").expect("a file");
        std::fs::write(repo.join("b.md"), "start\n").expect("a file");
        raw(&repo, &["add", "."], true);
        raw(&repo, &["commit", "-q", "-m", "base"], true);
        raw(&repo, &["checkout", "-q", "-b", "side"], true);
        std::fs::write(repo.join("b.md"), "side\n").expect("a file");
        raw(&repo, &["commit", "-q", "-am", "side"], true);
        raw(&repo, &["checkout", "-q", "main"], true);
        std::fs::write(repo.join("a.md"), "main\n").expect("a file");
        raw(&repo, &["commit", "-q", "-am", "main"], true);
        raw(&repo, &["merge", "-q", "--no-ff", "-m", "Merge side", "side"], true);

        let found = handle(&repo)
            .merge_resolved_paths(&merge_at_head(&repo))
            .await
            .expect("the merge is read");

        assert_eq!(found, []);
    }
}
