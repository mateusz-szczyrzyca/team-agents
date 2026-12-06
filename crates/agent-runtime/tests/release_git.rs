//! The git calls of the harness's release commit, read from real repositories in temporary directories, isolated from
//! the configuration of the machine: a file as a commit has it, a commit of chosen paths, the undoing of a commit, and
//! the paths a merge left in conflict.

#[cfg(test)]
mod release_git {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::ids::BranchName;
    use agent_core::repo_path::RepoPath;
    use agent_runtime::git::{CommitIdentity, Git, GitError, MergeOutcome, RevertOutcome, Revision};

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

    /// A handle that commits as the harness identity of the tests, with no configuration of the machine.
    fn handle(dir: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(dir.to_str().expect("a UTF-8 path")).expect("an absolute path"),
            CommitIdentity::new("Harness".to_owned(), "harness@example.com".to_owned(), None),
        )
        .without_ambient_config()
    }

    /// A handle whose commits are signed with a key that does not exist, so that every commit it makes fails.
    fn signing_handle(dir: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(dir.to_str().expect("a UTF-8 path")).expect("an absolute path"),
            CommitIdentity::new(
                "Harness".to_owned(),
                "harness@example.com".to_owned(),
                Some(AbsolutePath::from_str("/nonexistent/signing-key").expect("an absolute path")),
            ),
        )
    }

    /// A repository on `main` with `WhatsNew.md` and `Cargo.lock` committed.
    fn repository() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let repo = tmp.path().canonicalize().expect("a real path").join("repo");
        std::fs::create_dir(&repo).expect("the repository directory");
        raw(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("WhatsNew.md"), "# What's new\n\n## agent 0.1.0\n").expect("a file");
        std::fs::write(repo.join("Cargo.lock"), "version = 4\n").expect("a file");
        std::fs::create_dir(repo.join("changes")).expect("a directory");
        std::fs::write(repo.join("changes/next.md"), "### Bug fixes\n- [agent] Fixed.\n").expect("a file");
        raw(&repo, &["add", "."]);
        raw(&repo, &["commit", "-q", "-m", "base"]);
        (tmp, repo)
    }

    fn path(text: &str) -> RepoPath {
        RepoPath::try_from(text.to_owned()).expect("a repository path")
    }

    // Rule: a file is read as the commit has it, not as the tree has it now.
    #[tokio::test]
    async fn a_file_is_read_as_the_revision_has_it() {
        let (_tmp, repo) = repository();
        std::fs::write(repo.join("WhatsNew.md"), "changed\n").expect("a file");

        let found = handle(&repo)
            .file_at(&Revision::Head, &path("WhatsNew.md"))
            .await
            .expect("the file is read");

        assert_eq!(found.as_deref(), Some("# What's new\n\n## agent 0.1.0\n"));
    }

    // Rule: a revision without the file answers none, which is not an error.
    #[tokio::test]
    async fn a_file_the_revision_does_not_have_is_none() {
        let (_tmp, repo) = repository();

        let found = handle(&repo)
            .file_at(&Revision::Head, &path("missing.md"))
            .await
            .expect("the revision is read");

        assert_eq!(found, None);
    }

    // Rule: the commit has the paths named, the files written and the files deleted, and nothing else, with the identity
    // of the handle.
    #[tokio::test]
    async fn the_commit_of_paths_has_the_written_and_the_deleted_files_only() {
        let (_tmp, repo) = repository();
        std::fs::write(
            repo.join("WhatsNew.md"),
            "# What's new\n\n## agent 0.2.0\n\n## agent 0.1.0\n",
        )
        .expect("a file");
        std::fs::remove_file(repo.join("changes/next.md")).expect("the fragment goes");
        std::fs::write(repo.join("other.txt"), "left alone\n").expect("a file");
        let git = handle(&repo);

        let head = git
            .commit_paths(
                &[path("WhatsNew.md"), path("changes/next.md")],
                "Release agent 0.2.0 for #7",
            )
            .await
            .expect("the commit is made");

        assert_eq!(raw(&repo, &["rev-parse", "HEAD"]), head.to_string());
        assert_eq!(
            raw(&repo, &["log", "-1", "--format=%s|%an|%ae"]),
            "Release agent 0.2.0 for #7|Harness|harness@example.com"
        );
        assert_eq!(
            git.commit_paths_changed(&head).await.expect("the paths are read"),
            [path("WhatsNew.md"), path("changes/next.md")]
        );
        assert_eq!(raw(&repo, &["status", "--porcelain"]), "?? other.txt");
    }

    // Rule: a path with nothing changed in it cannot be committed: no empty release commit is made.
    #[tokio::test]
    async fn a_commit_of_paths_with_no_change_is_refused() {
        let (_tmp, repo) = repository();

        let error = handle(&repo)
            .commit_paths(&[path("WhatsNew.md")], "Release")
            .await
            .expect_err("nothing to commit");

        assert!(matches!(error, GitError::Failed { .. }), "{error:?}");
    }

    // Rule: a commit of no path is refused before anything is staged: the index stays as it was.
    #[tokio::test]
    async fn a_commit_of_no_path_is_refused_and_stages_nothing() {
        let (_tmp, repo) = repository();
        std::fs::write(repo.join("stray.txt"), "stray\n").expect("a file");

        let error = handle(&repo)
            .commit_paths(&[], "Release")
            .await
            .expect_err("no path to commit");

        assert!(matches!(error, GitError::NoPaths), "{error:?}");
        assert_eq!(raw(&repo, &["status", "--porcelain"]), "?? stray.txt");
    }

    // Rule: a revert makes a new commit that undoes the commit: the tree is as before it.
    #[tokio::test]
    async fn a_revert_undoes_the_commit_in_a_new_commit() {
        let (_tmp, repo) = repository();
        std::fs::write(repo.join("WhatsNew.md"), "released\n").expect("a file");
        let git = handle(&repo);
        let release = git
            .commit_paths(&[path("WhatsNew.md")], "Release agent 0.2.0 for #7")
            .await
            .expect("the commit is made");

        let outcome = git
            .revert_commit(&release, "Revert the release of #7")
            .await
            .expect("the revert is tried");

        let RevertOutcome::Reverted { head } = outcome else {
            panic!("the revert should be clean: {outcome:?}");
        };
        assert_eq!(raw(&repo, &["rev-parse", "HEAD"]), head.to_string());
        assert_eq!(raw(&repo, &["log", "-1", "--format=%s"]), "Revert the release of #7");
        assert_eq!(
            std::fs::read_to_string(repo.join("WhatsNew.md")).expect("a file"),
            "# What's new\n\n## agent 0.1.0\n"
        );
    }

    // Rule: a revert that collides with a later change is abandoned and leaves the tree as it was.
    #[tokio::test]
    async fn a_revert_that_collides_leaves_the_tree_as_it_was() {
        let (_tmp, repo) = repository();
        std::fs::write(repo.join("WhatsNew.md"), "released\n").expect("a file");
        let git = handle(&repo);
        let release = git
            .commit_paths(&[path("WhatsNew.md")], "Release agent 0.2.0 for #7")
            .await
            .expect("the commit is made");
        std::fs::write(repo.join("WhatsNew.md"), "edited later\n").expect("a file");
        let later = git
            .commit_paths(&[path("WhatsNew.md")], "Edit later")
            .await
            .expect("the commit is made");

        let outcome = git
            .revert_commit(&release, "Revert the release of #7")
            .await
            .expect("the revert is tried");

        assert_eq!(outcome, RevertOutcome::Conflicted);
        assert_eq!(raw(&repo, &["rev-parse", "HEAD"]), later.to_string());
        assert_eq!(raw(&repo, &["status", "--porcelain"]), "");
    }

    // Rule: files written for a commit that failed are put back as HEAD has them, in the index and in the tree.
    #[tokio::test]
    async fn a_commit_that_fails_leaves_its_paths_restorable() {
        let (_tmp, repo) = repository();
        std::fs::write(repo.join("WhatsNew.md"), "released\n").expect("a file");
        std::fs::remove_file(repo.join("changes/next.md")).expect("the fragment goes");
        let git = signing_handle(&repo);
        let paths = [path("WhatsNew.md"), path("changes/next.md")];

        let refused = git.commit_paths(&paths, "Release agent 0.2.0 for #7").await;
        assert!(matches!(refused, Err(GitError::Failed { .. })), "{refused:?}");
        git.restore_paths(&paths).await.expect("the paths are restored");

        assert_eq!(raw(&repo, &["status", "--porcelain"]), "");
        assert_eq!(
            std::fs::read_to_string(repo.join("changes/next.md")).expect("the fragment is back"),
            "### Bug fixes\n- [agent] Fixed.\n"
        );
    }

    // Rule: nothing to restore is a mistake of the caller, as for a commit of no path.
    #[tokio::test]
    async fn restoring_no_path_is_refused() {
        let (_tmp, repo) = repository();
        let refused = handle(&repo).restore_paths(&[]).await;
        assert!(matches!(refused, Err(GitError::NoPaths)), "{refused:?}");
    }

    // Rule: a revert whose commit fails leaves the tree as it was, not half reverted.
    #[tokio::test]
    async fn a_revert_whose_commit_fails_leaves_the_tree_as_it_was() {
        let (_tmp, repo) = repository();
        std::fs::write(repo.join("WhatsNew.md"), "released\n").expect("a file");
        let git = handle(&repo);
        let release = git
            .commit_paths(&[path("WhatsNew.md")], "Release agent 0.2.0 for #7")
            .await
            .expect("the commit is made");
        let git = signing_handle(&repo);

        let refused = git.revert_commit(&release, "Revert the release of #7").await;

        assert!(matches!(refused, Err(GitError::Failed { .. })), "{refused:?}");
        assert_eq!(raw(&repo, &["rev-parse", "HEAD"]), release.to_string());
        assert_eq!(raw(&repo, &["status", "--porcelain"]), "");
    }

    // Rule: the paths a merge left in conflict are named, and a merge ends with the files the caller resolved.
    #[tokio::test]
    async fn a_merge_in_conflict_is_ended_with_the_resolved_files() {
        let (_tmp, repo) = repository();
        raw(&repo, &["switch", "-q", "-c", "work"]);
        std::fs::write(
            repo.join("WhatsNew.md"),
            "# What's new\n\n## agent 0.2.0\n\n## agent 0.1.0\n",
        )
        .expect("a file");
        raw(&repo, &["commit", "-q", "-am", "work"]);
        raw(&repo, &["switch", "-q", "main"]);
        std::fs::write(
            repo.join("WhatsNew.md"),
            "# What's new\n\n## agent 0.3.0\n\n## agent 0.1.0\n",
        )
        .expect("a file");
        raw(&repo, &["commit", "-q", "-am", "main moves"]);
        raw(&repo, &["switch", "-q", "work"]);
        let git = handle(&repo);
        let outcome = git
            .merge_no_ff(&BranchName::from_str("main").expect("a branch"), "Merge main")
            .await
            .expect("the merge is tried");
        assert_eq!(outcome, MergeOutcome::Conflicted);

        let unmerged = git.unmerged_paths().await.expect("the paths are read");
        std::fs::write(
            repo.join("WhatsNew.md"),
            "# What's new\n\n## agent 0.3.0\n\n## agent 0.1.0\n",
        )
        .expect("a file");
        let head = git.conclude_merge(&unmerged).await.expect("the merge ends");

        assert_eq!(unmerged, [path("WhatsNew.md")]);
        assert_eq!(raw(&repo, &["rev-parse", "HEAD"]), head.to_string());
        assert_eq!(
            raw(&repo, &["rev-list", "--parents", "-1", "HEAD"]).split(' ').count(),
            3
        );
        assert_eq!(raw(&repo, &["status", "--porcelain"]), "");
    }
}
