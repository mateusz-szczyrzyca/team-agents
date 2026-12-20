//! Repository-configured PR size exclusions replace the PR-1 defaults while configured test paths stay excluded.

#[cfg(test)]
mod size_exclude {
    use std::os::unix::ffi::OsStringExt;
    use std::path::Path;
    use std::process::Command;

    use agent_core::config::default_size_exclude;
    use agent_core::repo_path::PathPatterns;
    use agent_core::state::CommitId;
    use agent_runtime::git::{CommitIdentity, Git, Revision};
    use agent_runtime::git::{GitError, GitLimits, GitOperation};

    fn git(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {:?}", output.stderr);
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end_matches('\n')
            .to_owned()
    }

    fn commit(repo: &Path) -> CommitId {
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-qm", "Fixture", "--allow-empty"]);
        git(repo, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    fn fixture() -> (tempfile::TempDir, Git, CommitId) {
        let temp = tempfile::tempdir().unwrap();
        git(temp.path(), &["init", "-q", "-b", "main"]);
        let base = commit(temp.path());
        let handle = Git::new(
            temp.path().to_str().unwrap().parse().unwrap(),
            CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
        );
        (temp, handle, base)
    }

    fn patterns(texts: &[&str]) -> PathPatterns {
        PathPatterns::try_from(texts.iter().map(|text| text.parse().unwrap()).collect::<Vec<_>>()).unwrap()
    }

    fn write(repo: &Path, path: &str, lines: usize) {
        let file = repo.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "line\n".repeat(lines)).unwrap();
    }

    #[tokio::test]
    async fn configured_size_exclude_replaces_the_pr1_defaults() {
        let (temp, handle, base) = fixture();
        write(temp.path(), "docs/guide.md", 20);
        write(temp.path(), "src/a.rs", 5);
        write(temp.path(), "tests/a.rs", 7);
        write(temp.path(), "Cargo.lock", 9);
        let head = commit(temp.path());
        let count = handle
            .pull_request_size_with_exclusions(
                &Revision::Commit(base),
                &head,
                &PathPatterns::default(),
                &patterns(&["docs/"]),
            )
            .await
            .unwrap();
        assert_eq!(count, 21);
    }

    #[tokio::test]
    async fn default_size_exclude_leaves_out_the_pr1_paths_at_any_depth() {
        let (temp, handle, base) = fixture();
        for (path, lines) in [
            ("tests/a.rs", 3),
            ("tests/deep/a.rs", 4),
            ("sub/tests/a.rs", 5),
            ("sub/deep/tests/a.rs", 6),
            ("tests.rs", 7),
            ("sub/deep/tests.rs", 8),
            ("benches/a.rs", 9),
            ("sub/deep/benches/a.rs", 10),
            ("Cargo.lock", 11),
            ("sub/Cargo.lock", 12),
            ("a.snap", 13),
            ("sub/a.snap", 14),
            ("src/a.rs", 15),
        ] {
            write(temp.path(), path, lines);
        }
        let head = commit(temp.path());
        let base = Revision::Commit(base);
        let count = handle
            .pull_request_size_with_exclusions(&base, &head, &PathPatterns::default(), &default_size_exclude())
            .await
            .unwrap();
        assert_eq!(count, 15);
        assert_eq!(handle.pull_request_size(&base, &head).await.unwrap(), 15);
    }

    #[tokio::test]
    async fn size_exclude_and_configured_test_paths_are_both_left_out() {
        let (temp, handle, base) = fixture();
        write(temp.path(), "docs/guide.md", 20);
        write(temp.path(), "src/a.rs", 5);
        write(temp.path(), "src/a_tests.rs", 30);
        let head = commit(temp.path());
        let count = handle
            .pull_request_size_with_exclusions(
                &Revision::Commit(base),
                &head,
                &patterns(&["*_tests.rs"]),
                &patterns(&["docs/"]),
            )
            .await
            .unwrap();
        assert_eq!(count, 5);
    }

    #[tokio::test]
    async fn size_exclude_without_a_slash_matches_a_file_name_at_any_depth() {
        let (temp, handle, base) = fixture();
        write(temp.path(), "root.log", 2);
        write(temp.path(), "sub/a.log", 3);
        write(temp.path(), "src/a.rs", 4);
        let head = commit(temp.path());
        let count = handle
            .pull_request_size_with_exclusions(
                &Revision::Commit(base),
                &head,
                &PathPatterns::default(),
                &patterns(&["*.log"]),
            )
            .await
            .unwrap();
        assert_eq!(count, 4);
    }

    #[tokio::test]
    async fn an_unchanged_rename_into_an_excluded_directory_counts_nothing() {
        let (temp, handle, _) = fixture();
        write(temp.path(), "code.rs", 30);
        let base = commit(temp.path());
        std::fs::create_dir_all(temp.path().join("docs")).unwrap();
        std::fs::rename(temp.path().join("code.rs"), temp.path().join("docs/code.rs")).unwrap();
        let head = commit(temp.path());
        let count = handle
            .pull_request_size_with_exclusions(
                &Revision::Commit(base),
                &head,
                &PathPatterns::default(),
                &patterns(&["docs/"]),
            )
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn size_exclude_matches_unicode_characters_not_bytes() {
        let (temp, handle, base) = fixture();
        write(temp.path(), "é.rs", 3);
        let head = commit(temp.path());
        let count = handle
            .pull_request_size_with_exclusions(
                &Revision::Commit(base),
                &head,
                &PathPatterns::default(),
                &patterns(&["??.rs"]),
            )
            .await
            .unwrap();
        assert_eq!(count, 3);
    }

    #[tokio::test]
    async fn a_large_excluded_file_does_not_truncate_the_count() {
        let (temp, handle, base) = fixture();
        let mut lock = "x".repeat(1_100_000);
        lock.push('\n');
        std::fs::write(temp.path().join("Cargo.lock"), lock).unwrap();
        write(temp.path(), "src/lib.rs", 20);
        let head = commit(temp.path());
        let count = handle.pull_request_size(&Revision::Commit(base), &head).await.unwrap();
        assert_eq!(count, 20);
    }

    #[tokio::test]
    async fn a_non_utf8_excluded_file_is_not_read() {
        let (temp, handle, base) = fixture();
        std::fs::create_dir_all(temp.path().join("tests")).unwrap();
        std::fs::write(temp.path().join("tests/latin1.txt"), b"caf\xe9\n").unwrap();
        write(temp.path(), "src/lib.rs", 20);
        let head = commit(temp.path());
        let count = handle.pull_request_size(&Revision::Commit(base), &head).await.unwrap();
        assert_eq!(count, 20);
    }

    #[tokio::test]
    async fn a_modified_rename_into_an_included_path_counts_only_changed_lines() {
        let (temp, handle, _) = fixture();
        write(temp.path(), "code.rs", 30);
        let base = commit(temp.path());
        std::fs::create_dir_all(temp.path().join("src")).unwrap();
        std::fs::rename(temp.path().join("code.rs"), temp.path().join("src/code.rs")).unwrap();
        let mut content = "line\n".repeat(30);
        content.push_str("added\n");
        std::fs::write(temp.path().join("src/code.rs"), content).unwrap();
        let head = commit(temp.path());
        let count = handle
            .pull_request_size_with_exclusions(&Revision::Commit(base), &head, &PathPatterns::default(), &patterns(&[]))
            .await
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn a_reordered_rename_reported_as_r100_counts_the_changed_lines() {
        let (temp, handle, _) = fixture();
        let lines = (1..=30)
            .map(|number| format!("line {number}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(temp.path().join("code.rs"), lines).unwrap();
        let base = commit(temp.path());
        std::fs::create_dir_all(temp.path().join("src")).unwrap();
        std::fs::rename(temp.path().join("code.rs"), temp.path().join("src/code.rs")).unwrap();
        let reordered = (1..=30)
            .rev()
            .map(|number| format!("line {number}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(temp.path().join("src/code.rs"), reordered).unwrap();
        let head = commit(temp.path());
        let count = handle
            .pull_request_size_with_exclusions(&Revision::Commit(base), &head, &PathPatterns::default(), &patterns(&[]))
            .await
            .unwrap();
        assert_eq!(count, 58);
    }

    #[tokio::test]
    async fn a_non_utf8_file_name_is_skipped() {
        let (temp, handle, base) = fixture();
        std::fs::create_dir_all(temp.path().join("tests")).unwrap();
        let path = temp
            .path()
            .join(std::ffi::OsString::from_vec(b"tests/\xe9.txt".to_vec()));
        std::fs::write(path, b"caf\xe9\n").unwrap();
        write(temp.path(), "src/lib.rs", 20);
        let head = commit(temp.path());
        let count = handle.pull_request_size(&Revision::Commit(base), &head).await.unwrap();
        assert_eq!(count, 20);
    }

    #[tokio::test]
    async fn a_rename_from_a_non_utf8_name_to_an_included_path_is_counted() {
        let (temp, handle, _) = fixture();
        std::fs::create_dir_all(temp.path().join("src")).unwrap();
        let source = temp.path().join(std::ffi::OsString::from_vec(b"src/\xe9.rs".to_vec()));
        std::fs::write(&source, "line\n".repeat(30)).unwrap();
        let base = commit(temp.path());
        std::fs::rename(&source, temp.path().join("src/lib.rs")).unwrap();
        let mut content = "line\n".repeat(30);
        content.push_str("added\n");
        std::fs::write(temp.path().join("src/lib.rs"), content).unwrap();
        let head = commit(temp.path());
        let count = handle.pull_request_size(&Revision::Commit(base), &head).await.unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn an_unparseable_production_path_is_an_error() {
        let (temp, handle, base) = fixture();
        std::fs::create_dir_all(temp.path().join("src")).unwrap();
        let path = temp.path().join(std::ffi::OsString::from_vec(b"src/\xe9.rs".to_vec()));
        std::fs::write(path, "line\n".repeat(3)).unwrap();
        write(temp.path(), "src/lib.rs", 20);
        let head = commit(temp.path());
        let result = handle.pull_request_size(&Revision::Commit(base), &head).await;
        assert!(
            matches!(
                result,
                Err(GitError::NotUtf8 {
                    operation: GitOperation::Diff,
                    ..
                })
            ),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn a_rename_from_an_excluded_path_to_a_quoted_unicode_path_is_counted() {
        let (temp, handle, _) = fixture();
        write(temp.path(), "tests/old.rs", 30);
        let base = commit(temp.path());
        std::fs::create_dir_all(temp.path().join("src")).unwrap();
        std::fs::rename(temp.path().join("tests/old.rs"), temp.path().join("src/é.rs")).unwrap();
        let mut content = "line\n".repeat(30);
        content.push_str("added\n");
        std::fs::write(temp.path().join("src/é.rs"), content).unwrap();
        let head = commit(temp.path());
        let count = handle.pull_request_size(&Revision::Commit(base), &head).await.unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn a_rename_from_an_excluded_path_to_a_quoted_unicode_path_with_five_added_lines_counts_five() {
        let (temp, handle, _) = fixture();
        write(temp.path(), "tests/foo.rs", 30);
        let base = commit(temp.path());
        std::fs::create_dir_all(temp.path().join("src")).unwrap();
        std::fs::rename(temp.path().join("tests/foo.rs"), temp.path().join("src/é.rs")).unwrap();
        let mut content = "line\n".repeat(30);
        content.push_str(&"added\n".repeat(5));
        std::fs::write(temp.path().join("src/é.rs"), content).unwrap();
        let head = commit(temp.path());
        let count = handle.pull_request_size(&Revision::Commit(base), &head).await.unwrap();
        assert_eq!(count, 5);
    }

    #[tokio::test]
    async fn a_rename_to_a_quoted_included_path_with_escapes_is_counted() {
        let (temp, handle, _) = fixture();
        write(temp.path(), "tests/old.rs", 30);
        let base = commit(temp.path());
        std::fs::create_dir_all(temp.path().join("src")).unwrap();
        std::fs::rename(temp.path().join("tests/old.rs"), temp.path().join("src/a\"b.rs")).unwrap();
        let mut content = "line\n".repeat(30);
        content.push_str("added\n");
        std::fs::write(temp.path().join("src/a\"b.rs"), content).unwrap();
        let head = commit(temp.path());
        let count = handle.pull_request_size(&Revision::Commit(base), &head).await.unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn a_truncated_changed_path_list_is_an_error_not_zero() {
        let (temp, handle, base) = fixture();
        for index in 0..100 {
            write(temp.path(), &format!("snapshot{index:03}.snap"), 1);
        }
        write(temp.path(), "z.rs", 20);
        let head = commit(temp.path());
        let handle = handle.with_limits(GitLimits {
            max_output_bytes: 768,
            ..GitLimits::default()
        });
        let result = handle.pull_request_size(&Revision::Commit(base), &head).await;
        assert!(
            matches!(
                result,
                Err(GitError::OutputTooLong {
                    operation: GitOperation::Diff,
                    limit: 768
                })
            ),
            "got {result:?}"
        );
    }
}
