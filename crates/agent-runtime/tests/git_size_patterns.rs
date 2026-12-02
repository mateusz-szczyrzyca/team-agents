//! Configured test paths are excluded from the size at the named commit.

#[cfg(test)]
mod size_patterns {
    use std::path::Path;
    use std::process::Command;

    use agent_core::repo_path::PathPatterns;
    use agent_core::state::CommitId;
    use agent_runtime::git::{CommitIdentity, Git, Revision};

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

    fn patterns() -> PathPatterns {
        PathPatterns::try_from(vec!["*_tests.rs".parse().unwrap()]).unwrap()
    }

    fn sibling_files(repo: &Path) -> CommitId {
        std::fs::create_dir(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.rs"), "code\n".repeat(10)).unwrap();
        std::fs::write(repo.join("src/a_tests.rs"), "test\n".repeat(100)).unwrap();
        commit(repo)
    }

    #[tokio::test]
    async fn size_leaves_out_sibling_test_modules_the_list_names() {
        let (temp, handle, base) = fixture();
        let head = sibling_files(temp.path());
        assert_eq!(
            handle
                .pull_request_size_excluding(&Revision::Commit(base), &head, &patterns())
                .await
                .unwrap(),
            10
        );
    }

    #[tokio::test]
    async fn size_with_no_list_counts_as_before() {
        let (temp, handle, base) = fixture();
        let head = sibling_files(temp.path());
        let base = Revision::Commit(base);
        let count = handle
            .pull_request_size_excluding(&base, &head, &PathPatterns::default())
            .await
            .unwrap();
        assert_eq!(count, 110);
        assert_eq!(handle.pull_request_size(&base, &head).await.unwrap(), count);
    }

    #[tokio::test]
    async fn size_leaves_out_a_renamed_and_a_deleted_test_file() {
        let (temp, handle, _) = fixture();
        std::fs::write(temp.path().join("old_tests.rs"), "retained\n".repeat(100)).unwrap();
        std::fs::write(temp.path().join("deleted_tests.rs"), "deleted\n".repeat(20)).unwrap();
        let base = commit(temp.path());
        git(temp.path(), &["mv", "old_tests.rs", "renamed_tests.rs"]);
        std::fs::write(
            temp.path().join("renamed_tests.rs"),
            format!("{}added\n", "retained\n".repeat(100)),
        )
        .unwrap();
        std::fs::remove_file(temp.path().join("deleted_tests.rs")).unwrap();
        let head = commit(temp.path());
        assert_eq!(
            handle
                .pull_request_size_excluding(&Revision::Commit(base), &head, &patterns())
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn size_matches_the_pr1_command_with_sibling_tests() {
        let (temp, handle, base) = fixture();
        let head = sibling_files(temp.path());
        let range = format!("{base}...{head}");
        let patch = git(
            temp.path(),
            &[
                "diff",
                "-U100000",
                &range,
                "--",
                ".",
                ":!*Cargo.lock",
                ":!*.snap",
                ":!tests/*",
                ":!*/tests/*",
                ":!*/tests.rs",
                ":!benches/*",
                ":!*/benches/*",
                ":!*_tests.rs",
            ],
        );
        // This is the PR-1 awk program from the developer rules, executed independently.
        let program = r#"
/^diff --git / { hdr = 1; test = 0; armed = 0; next }
hdr { if (/^@@/) hdr = 0; next }
{ s = substr($0, 2) }
!test && s ~ /^#\[cfg\(test\)\]/ { armed = 1; next }
!test && armed && s != "" && s !~ /^[ #)]/ {
    if (s ~ /^(pub(\([a-z]+\))? +)?mod +[A-Za-z0-9_]+ *\{/) test = 1
    armed = 0
}
!test && !armed && /^[+-]/ { n++ }
END { print n + 0 }
"#;
        let patch_file = temp.path().join("patch.txt");
        std::fs::write(&patch_file, patch).unwrap();
        let output = Command::new("awk").arg(program).arg(patch_file).output().unwrap();
        assert!(output.status.success());
        let expected: usize = String::from_utf8(output.stdout).unwrap().trim().parse().unwrap();
        assert_eq!(expected, 10);
        assert_eq!(
            handle
                .pull_request_size_excluding(&Revision::Commit(base), &head, &patterns())
                .await
                .unwrap(),
            expected
        );
    }

    #[tokio::test]
    async fn size_matches_unquoted_unicode_paths_with_spaces() {
        let (temp, handle, base) = fixture();
        std::fs::write(temp.path().join("żółć sibling_tests.rs"), "test\n".repeat(20)).unwrap();
        std::fs::write(temp.path().join("żółć code.rs"), "code\n".repeat(3)).unwrap();
        let head = commit(temp.path());
        assert_eq!(
            handle
                .pull_request_size_excluding(&Revision::Commit(base), &head, &patterns())
                .await
                .unwrap(),
            3
        );
    }
}
