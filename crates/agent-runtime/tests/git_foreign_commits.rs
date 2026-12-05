//! Real-repository tests for [`Git::foreign_commits`]: detecting commits shared with other item branches and merges
//! whose non-first parents are not ancestors of the base.

#[cfg(test)]
mod git_foreign_commits {
    use std::fmt::Write as _;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::ids::BranchName;
    use agent_core::state::CommitId;
    use agent_runtime::git::{CommitIdentity, Foreign, ForeignCommit, ForeignMerge, Git, GitError, Revision};

    /// Runs real git for the setup of a test and returns its output without the last line break.
    fn raw(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always"])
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

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn handle(dir: &Path) -> Git {
        Git::new(
            abs(dir),
            CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
        )
    }

    fn branch(name: &str) -> BranchName {
        BranchName::from_str(name).unwrap()
    }

    fn head_of(repo: &Path) -> CommitId {
        raw(repo, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    fn write(repo: &Path, relative: &str, bytes: &[u8]) {
        let full = repo.join(relative);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, bytes).unwrap();
    }

    fn commit_all(repo: &Path, message: &str) -> CommitId {
        raw(repo, &["add", "-A"]);
        raw(repo, &["commit", "-q", "-m", message]);
        head_of(repo)
    }

    /// Creates a bare `origin` and a working clone with an initial commit on `main` pushed to `origin/main`.
    fn repository_with_origin() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin.git");
        let repo = tmp.path().join("work");
        std::fs::create_dir(&origin).unwrap();
        raw(&origin, &["init", "-q", "--bare", "-b", "main"]);
        raw(
            tmp.path(),
            &["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()],
        );
        write(&repo, "base.txt", b"base\n");
        commit_all(&repo, "base commit");
        raw(&repo, &["push", "-q", "-u", "origin", "main"]);
        (tmp, origin, repo)
    }

    #[tokio::test]
    async fn own_commits_on_item_branch_report_no_foreign_commits_or_merges() {
        let (_tmp, _origin, repo) = repository_with_origin();
        raw(&repo, &["switch", "-q", "-c", "item-y"]);
        write(&repo, "y.txt", b"y\n");
        commit_all(&repo, "Y work");

        raw(&repo, &["switch", "-q", "-c", "item-x", "origin/main"]);
        write(&repo, "x1.txt", b"1\n");
        commit_all(&repo, "X first commit");
        write(&repo, "x2.txt", b"2\n");
        let tip = commit_all(&repo, "X second commit");

        let foreign = handle(&repo)
            .foreign_commits(&Revision::RemoteBranch(branch("main")), tip, &[branch("item-y")])
            .await
            .unwrap();

        assert_eq!(foreign, Foreign::default());
        assert!(foreign.is_empty());
    }

    #[tokio::test]
    async fn merging_another_item_branch_reports_the_merge_and_its_commits() {
        let (_tmp, _origin, repo) = repository_with_origin();
        raw(&repo, &["switch", "-q", "-c", "item-y"]);
        write(&repo, "y1.txt", b"1\n");
        let y1 = commit_all(&repo, "Y first — café");
        write(&repo, "y2.txt", b"2\n");
        let y2 = commit_all(&repo, "Y second");

        raw(&repo, &["switch", "-q", "-c", "item-x", "origin/main"]);
        write(&repo, "x1.txt", b"x\n");
        commit_all(&repo, "X own commit");
        raw(
            &repo,
            &["merge", "-q", "--no-ff", "-m", "Merge item-y into item-x", "item-y"],
        );
        let merge = head_of(&repo);

        let foreign = handle(&repo)
            .foreign_commits(
                &Revision::RemoteBranch(branch("main")),
                merge.clone(),
                &[branch("item-y")],
            )
            .await
            .unwrap();

        assert_eq!(
            foreign.from_items,
            vec![
                ForeignCommit {
                    commit: y1,
                    branch: branch("item-y"),
                    subject: "Y first — café".to_owned(),
                },
                ForeignCommit {
                    commit: y2.clone(),
                    branch: branch("item-y"),
                    subject: "Y second".to_owned(),
                },
            ]
        );
        assert_eq!(
            foreign.merges,
            vec![ForeignMerge {
                commit: merge,
                parent: y2,
                subject: "Merge item-y into item-x".to_owned(),
            }]
        );
    }

    #[tokio::test]
    async fn merging_moved_origin_main_reports_no_foreign_commits_or_merges() {
        let (_tmp, _origin, repo) = repository_with_origin();
        raw(&repo, &["switch", "-q", "-c", "item-x", "origin/main"]);
        write(&repo, "x.txt", b"x\n");
        commit_all(&repo, "X work");

        // Advance main and push to origin/main.
        raw(&repo, &["switch", "-q", "main"]);
        write(&repo, "main-moved.txt", b"moved\n");
        commit_all(&repo, "Main moved forward");
        raw(&repo, &["push", "-q", "origin", "main"]);

        // Merge origin/main into item-x.
        raw(&repo, &["switch", "-q", "item-x"]);
        raw(
            &repo,
            &["merge", "-q", "--no-ff", "-m", "Merge origin/main", "origin/main"],
        );
        let tip = head_of(&repo);

        let foreign = handle(&repo)
            .foreign_commits(&Revision::RemoteBranch(branch("main")), tip, &[])
            .await
            .unwrap();

        assert_eq!(foreign, Foreign::default());
        assert!(foreign.is_empty());
    }

    #[tokio::test]
    async fn branch_built_on_top_of_another_item_without_merge_reports_from_items() {
        let (_tmp, _origin, repo) = repository_with_origin();
        raw(&repo, &["switch", "-q", "-c", "item-y"]);
        write(&repo, "y1.txt", b"1\n");
        let y1 = commit_all(&repo, "Y base work");

        // Build item-x directly on top of item-y without a merge commit.
        raw(&repo, &["switch", "-q", "-c", "item-x", "item-y"]);
        write(&repo, "x1.txt", b"x\n");
        let tip = commit_all(&repo, "X on top of Y");

        let foreign = handle(&repo)
            .foreign_commits(
                &Revision::RemoteBranch(branch("main")),
                tip,
                &[branch("missing-branch"), branch("item-y")],
            )
            .await
            .unwrap();

        assert_eq!(
            foreign.from_items,
            vec![ForeignCommit {
                commit: y1,
                branch: branch("item-y"),
                subject: "Y base work".to_owned(),
            }]
        );
        assert_eq!(foreign.merges, []);
    }

    #[tokio::test]
    async fn range_over_the_commit_bound_returns_too_many_commits_error() {
        let (_tmp, _origin, repo) = repository_with_origin();
        let base_oid = raw(&repo, &["rev-parse", "origin/main"]);

        // Build 502 commits on refs/heads/item-huge using git fast-import.
        let mut script = String::new();
        for i in 1..=502_u32 {
            script.push_str("commit refs/heads/item-huge\n");
            writeln!(
                script,
                "committer Fixture <fixture@example.com> {} +0000",
                1_700_000_000 + i
            )
            .unwrap();
            let msg = format!("commit {i}\n");
            write!(script, "data {}\n{msg}", msg.len()).unwrap();
            if i == 1 {
                writeln!(script, "from {base_oid}").unwrap();
            }
            script.push_str("M 100644 inline count.txt\n");
            let body = format!("{i}\n");
            write!(script, "data {}\n{body}", body.len()).unwrap();
        }
        let mut child = Command::new("git")
            .args(["fast-import", "--quiet"])
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "fast-import failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let tip: CommitId = raw(&repo, &["rev-parse", "refs/heads/item-huge"]).parse().unwrap();
        let err = handle(&repo)
            .foreign_commits(&Revision::RemoteBranch(branch("main")), tip, &[])
            .await
            .unwrap_err();

        assert!(matches!(err, GitError::TooManyCommits { limit: 500 }), "{err:?}");
    }

    use agent_runtime::git::{CheckedTip, OtherItem, OtherStage};

    /// The item `name` as another item of the given `stage`.
    fn other(name: &str, stage: OtherStage) -> OtherItem {
        OtherItem {
            branch: branch(name),
            stage,
        }
    }

    // Finding 1 of PR #598: the item another item was built on keeps its own commits.
    #[tokio::test]
    async fn the_branch_another_item_was_built_on_reports_none_of_its_own_commits() {
        let (_tmp, _origin, repo) = repository_with_origin();
        raw(&repo, &["switch", "-q", "-c", "item-y"]);
        write(&repo, "y.txt", b"y\n");
        let y_tip = commit_all(&repo, "Y work");
        raw(&repo, &["switch", "-q", "-c", "item-x", "item-y"]);
        write(&repo, "x.txt", b"x\n");
        commit_all(&repo, "X on top of Y");

        let foreign = handle(&repo)
            .foreign_commits(&Revision::RemoteBranch(branch("main")), y_tip, &[branch("item-x")])
            .await
            .unwrap();

        assert_eq!(foreign, Foreign::default());
    }

    // Finding 7 of PR #598: a commit another item brought in through a merge of its own is foreign to a branch built
    // directly on it, which has no merge of its own.
    #[tokio::test]
    async fn a_commit_another_item_merged_in_is_foreign_to_a_branch_built_on_it_without_a_merge() {
        let (_tmp, _origin, repo) = repository_with_origin();
        raw(&repo, &["switch", "-q", "-c", "side"]);
        write(&repo, "side.txt", b"side\n");
        let side = commit_all(&repo, "Side work");
        raw(&repo, &["switch", "-q", "-c", "item-y", "origin/main"]);
        write(&repo, "y.txt", b"y\n");
        commit_all(&repo, "Y work");
        raw(&repo, &["merge", "-q", "--no-ff", "--no-edit", "side"]);
        raw(&repo, &["switch", "-q", "-c", "item-x", "side"]);
        write(&repo, "x.txt", b"x\n");
        let x_tip = commit_all(&repo, "X on side");

        let foreign = handle(&repo)
            .foreign_commits(&Revision::RemoteBranch(branch("main")), x_tip, &[branch("item-y")])
            .await
            .unwrap();

        assert_eq!(
            foreign,
            Foreign {
                from_items: vec![ForeignCommit {
                    commit: side,
                    branch: branch("item-y"),
                    subject: "Side work".to_owned(),
                }],
                merges: Vec::new(),
            }
        );
    }

    // Finding 1 of PR #598: of two items at one commit, the first to be published keeps it; the other is refused.
    #[tokio::test]
    async fn a_tip_shared_with_another_item_is_foreign_only_once_that_item_is_published() {
        let (_tmp, _origin, repo) = repository_with_origin();
        raw(&repo, &["switch", "-q", "-c", "item-y"]);
        write(&repo, "same.txt", b"same\n");
        let same = commit_all(&repo, "Same work");
        raw(&repo, &["branch", "item-x", "item-y"]);
        let checked = CheckedTip {
            tip: same.clone(),
            published: None,
        };
        let cases = [
            (OtherStage::InWork, Foreign::default()),
            (
                OtherStage::Published,
                Foreign {
                    from_items: vec![ForeignCommit {
                        commit: same.clone(),
                        branch: branch("item-y"),
                        subject: "Same work".to_owned(),
                    }],
                    merges: Vec::new(),
                },
            ),
        ];

        for (stage, expected) in cases {
            let foreign = handle(&repo)
                .foreign_commits_of(
                    &Revision::RemoteBranch(branch("main")),
                    &checked,
                    &[other("item-y", stage)],
                )
                .await
                .unwrap();

            assert_eq!(foreign, expected, "{stage:?}");
        }
    }

    // Finding 1 of PR #598: the commits a pull request already carries are its own, also when another item was built
    // on them and the branch has moved on since.
    #[tokio::test]
    async fn commits_already_published_in_the_own_pull_request_are_not_foreign() {
        let (_tmp, _origin, repo) = repository_with_origin();
        raw(&repo, &["switch", "-q", "-c", "item-y"]);
        write(&repo, "y1.txt", b"1\n");
        let published = commit_all(&repo, "Y work");
        raw(&repo, &["switch", "-q", "-c", "item-x", "item-y"]);
        write(&repo, "x.txt", b"x\n");
        commit_all(&repo, "X on top of Y");
        raw(&repo, &["switch", "-q", "item-y"]);
        write(&repo, "y2.txt", b"2\n");
        let tip = commit_all(&repo, "Y fix");

        let foreign = handle(&repo)
            .foreign_commits_of(
                &Revision::RemoteBranch(branch("main")),
                &CheckedTip {
                    tip,
                    published: Some(published),
                },
                &[other("item-x", OtherStage::InWork)],
            )
            .await
            .unwrap();

        assert_eq!(foreign, Foreign::default());
    }

    /// Makes `refs/heads/<name>` a branch of `count` commits after `origin/main`, through `git fast-import`.
    fn branch_of_commits(repo: &Path, name: &str, count: u32) {
        let base_oid = raw(repo, &["rev-parse", "origin/main"]);
        let mut script = String::new();
        for i in 1..=count {
            writeln!(script, "commit refs/heads/{name}").unwrap();
            writeln!(
                script,
                "committer Fixture <fixture@example.com> {} +0000",
                1_700_000_000 + i
            )
            .unwrap();
            let msg = format!("{name} {i}\n");
            write!(script, "data {}\n{msg}", msg.len()).unwrap();
            if i == 1 {
                writeln!(script, "from {base_oid}").unwrap();
            }
            script.push_str("M 100644 inline count.txt\n");
            let body = format!("{i}\n");
            write!(script, "data {}\n{body}", body.len()).unwrap();
        }
        let mut child = Command::new("git")
            .args(["fast-import", "--quiet"])
            .current_dir(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "fast-import failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Finding 10 of PR #598: the bound holds for the range of another item's branch too, not only for the tip's.
    #[tokio::test]
    async fn another_items_branch_over_the_commit_bound_returns_too_many_commits_error() {
        let (_tmp, _origin, repo) = repository_with_origin();
        branch_of_commits(&repo, "item-huge", 502);
        raw(&repo, &["switch", "-q", "-c", "item-x", "origin/main"]);
        write(&repo, "x.txt", b"x\n");
        let tip = commit_all(&repo, "X work");

        let err = handle(&repo)
            .foreign_commits(&Revision::RemoteBranch(branch("main")), tip, &[branch("item-huge")])
            .await
            .unwrap_err();

        assert!(matches!(err, GitError::TooManyCommits { limit: 500 }), "{err:?}");
    }
}
