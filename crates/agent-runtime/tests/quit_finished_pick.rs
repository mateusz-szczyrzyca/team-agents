//! Clearing a finished revert in a linked worktree, the case of issue #749, read from real repositories in temporary
//! directories and isolated from the configuration of the machine.

#[cfg(test)]
mod quit_finished_pick {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_runtime::git::{CommitIdentity, Git, GitError, GitOperation, PickCleared, PickKind};

    /// Runs git in `dir` with a fixed identity, and returns its output without checking how it ended.
    fn git_output(dir: &Path, args: &[&str]) -> Output {
        Command::new("git")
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
            .unwrap()
    }

    /// Runs git in `dir` and returns its standard output, failing the test when git does not succeed.
    fn raw(dir: &Path, args: &[&str]) -> String {
        let output = git_output(dir, args);
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    fn handle(dir: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(dir.to_str().unwrap()).unwrap(),
            CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
        )
    }

    /// Commits `content` as `a.txt`, with the message `Change to <content>`.
    fn change_a(repo: &Path, content: &str) {
        std::fs::write(repo.join("a.txt"), content).unwrap();
        raw(repo, &["add", "a.txt"]);
        raw(
            repo,
            &["commit", "-q", "-m", &format!("Change to {}", content.trim_end())],
        );
    }

    /// A repository with four commits that each change `a.txt`, so that reverting the middle ones conflicts.
    fn repository() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir(&repo).unwrap();
        raw(&repo, &["init", "-q", "-b", "main"]);
        for content in ["one\n", "two\n", "three\n", "four\n"] {
            change_a(&repo, content);
        }
        (tmp, repo)
    }

    // Issue #749: a revert of two commits, stopped at a conflict and committed, in a linked worktree. The sequencer
    // state lives in the worktree's own git directory; `quit_finished_pick` must find and clear it there.
    #[tokio::test]
    async fn quit_finished_pick_clears_a_finished_revert_in_a_linked_worktree() {
        let (tmp, repo) = repository();
        let member = tmp.path().canonicalize().unwrap().join("member");
        raw(
            &repo,
            &["worktree", "add", "-q", "-b", "member", member.to_str().unwrap()],
        );

        let stopped = git_output(&member, &["revert", "--no-edit", "HEAD~1", "HEAD~2"]);
        assert!(!stopped.status.success(), "the revert was expected to conflict");
        std::fs::write(member.join("a.txt"), "resolved\n").unwrap();
        raw(&member, &["add", "a.txt"]);
        raw(&member, &["commit", "-q", "--no-edit"]);

        assert_eq!(
            handle(&member).quit_finished_pick().await.unwrap(),
            PickCleared::Quit(PickKind::Revert)
        );
        assert!(!raw(&member, &["status"]).contains("Revert currently in progress"));
        raw(&member, &["switch", "-c", "next-item"]);
    }

    // A state file that is a symbolic link to itself cannot be looked at: the look fails with a loop, which is neither
    // "present" nor "absent". The error names the file and the operation, and is not taken for "no state".
    #[tokio::test]
    async fn quit_finished_pick_reports_a_state_file_that_cannot_be_looked_at() {
        let (_tmp, repo) = repository();
        let state = repo.join(".git/REVERT_HEAD");
        std::os::unix::fs::symlink(&state, &state).unwrap();

        let err = handle(&repo)
            .quit_finished_pick()
            .await
            .expect_err("a state file that cannot be looked at must not read as no state");

        match err {
            GitError::PathCheck {
                operation,
                path,
                source,
            } => {
                assert_eq!(operation, GitOperation::GitPath);
                assert_eq!(path, state);
                assert_ne!(source.kind(), std::io::ErrorKind::NotFound);
            }
            other => panic!("expected PathCheck, got {other:?}"),
        }
    }
}
