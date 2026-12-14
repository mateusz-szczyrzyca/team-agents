//! The hidden `agent _board_done_check <task>` as a process, the way the bus asks it at a `board_done`: a temporary
//! `AGENTS_HOME` with a task, its git worktree and the gate record the daemon writes after `agent gate`. Exit 0 is a
//! yes, exit 3 a no with one line on standard output.

#[cfg(test)]
mod board_done_check {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    /// The task of the home the tests build.
    const TASK: &str = "task-20261129-093000-abcd";

    /// The exit status of a no, which the bus reads.
    const NO: i32 = 3;

    /// Runs git in `dir` for the setup of a test and returns its output.
    fn git(dir: &Path, args: &[&str]) -> String {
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
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// A home with the directory of `TASK` and, in `worktrees/example/`, its worktree with one commit.
    struct Home {
        _dir: tempfile::TempDir,
        root: PathBuf,
        worktree: PathBuf,
        head: String,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap().join("home");
            let worktree = root.join("worktrees/example").join(TASK);
            std::fs::create_dir_all(&worktree).unwrap();
            std::fs::create_dir_all(root.join("tasks").join(TASK)).unwrap();
            git(&worktree, &["init", "-q", "-b", "main"]);
            std::fs::write(worktree.join("README.md"), "Hello\n").unwrap();
            git(&worktree, &["add", "README.md"]);
            git(&worktree, &["commit", "-q", "-m", "First"]);
            let head = git(&worktree, &["rev-parse", "HEAD"]);
            Self {
                _dir: dir,
                root,
                worktree,
                head,
            }
        }

        /// Writes the record the daemon keeps after a gate: `outcome` on `head`, on a tree that was `tree`.
        fn record_gate(&self, head: &str, tree: &str, outcome: &str) {
            let record = format!(
                "{{\"tree\":\"{tree}\",\"result\":{{\"head\":\"{head}\",\"finished_at\":\"2026-11-29T09:30:00Z\",\
                 \"outcome\":{{\"kind\":\"{outcome}\"}},\"log\":\"{}/tasks/{TASK}/gate-1.log\"}}}}",
                self.root.display()
            );
            std::fs::write(self.root.join("tasks").join(TASK).join("gate.json"), record).unwrap();
        }

        fn check(&self, task: &str) -> Output {
            Command::new(env!("CARGO_BIN_EXE_agent"))
                .args(["_board_done_check", task])
                .env("AGENTS_HOME", &self.root)
                .output()
                .unwrap()
        }
    }

    fn stdout(output: &Output) -> String {
        String::from_utf8(output.stdout.clone()).unwrap()
    }

    #[test]
    fn board_done_check_says_no_without_a_gate_and_yes_after_one() {
        let home = Home::new();
        let short = git(&home.worktree, &["rev-parse", "--short=7", "HEAD"]);

        let before = home.check(TASK);
        assert_eq!(before.status.code(), Some(NO), "{before:?}");
        assert_eq!(
            stdout(&before),
            format!("no gate passed at {short}: run agent gate in your worktree, then board_done again\n")
        );

        home.record_gate(&home.head, "clean", "passed");
        let after = home.check(TASK);
        assert_eq!(after.status.code(), Some(0), "{after:?}");
        assert_eq!(stdout(&after), "");

        std::fs::write(home.worktree.join("README.md"), "Changed\n").unwrap();
        let dirty = home.check(TASK);
        assert_eq!(dirty.status.code(), Some(NO), "{dirty:?}");

        git(&home.worktree, &["commit", "-q", "-a", "-m", "Second"]);
        let moved = home.check(TASK);
        assert_eq!(moved.status.code(), Some(NO), "{moved:?}");
        let new_short = git(&home.worktree, &["rev-parse", "--short=7", "HEAD"]);
        assert_eq!(
            stdout(&moved),
            format!("no gate passed at {new_short}: run agent gate in your worktree, then board_done again\n")
        );
    }

    #[test]
    fn board_done_check_says_no_after_a_failed_gate() {
        let home = Home::new();
        let record = format!(
            "{{\"tree\":\"clean\",\"result\":{{\"head\":\"{}\",\"finished_at\":\"2026-11-29T09:30:00Z\",\
             \"outcome\":{{\"kind\":\"failed\",\"exit_code\":2}},\"log\":\"{}/tasks/{TASK}/gate-1.log\"}}}}",
            home.head,
            home.root.display()
        );
        std::fs::write(home.root.join("tasks").join(TASK).join("gate.json"), record).unwrap();

        let output = home.check(TASK);

        assert_eq!(output.status.code(), Some(NO), "{output:?}");
    }

    #[test]
    fn board_done_check_says_yes_for_a_task_without_a_worktree() {
        let home = Home::new();
        std::fs::remove_dir_all(&home.worktree).unwrap();

        let output = home.check(TASK);

        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }

    #[test]
    fn board_done_check_of_an_unknown_task_says_no() {
        let home = Home::new();

        let output = home.check("task-20261129-093000-zzzz");

        assert_eq!(output.status.code(), Some(NO), "{output:?}");
        assert!(
            stdout(&output).contains("task-20261129-093000-zzzz"),
            "the message names the task: {output:?}"
        );
    }

    #[test]
    fn board_done_check_says_no_when_the_worktree_is_not_a_repository() {
        let home = Home::new();
        home.record_gate(&home.head, "clean", "passed");
        std::fs::remove_dir_all(home.worktree.join(".git")).unwrap();

        let output = home.check(TASK);

        assert_eq!(output.status.code(), Some(NO), "{output:?}");
        let message = stdout(&output);
        assert!(
            message.starts_with(&format!("cannot read the worktree {}", home.worktree.display())),
            "the message names the worktree: {message}"
        );
    }

    #[test]
    fn board_done_check_reads_the_gate_record_that_was_moved_to_records() {
        let home = Home::new();
        std::fs::create_dir_all(home.root.join("records").join(TASK)).unwrap();
        let record = format!(
            "{{\"tree\":\"clean\",\"result\":{{\"head\":\"{}\",\"finished_at\":\"2026-11-29T09:30:00Z\",\
             \"outcome\":{{\"kind\":\"passed\"}},\"log\":\"{}/tasks/{TASK}/gate-1.log\"}}}}",
            home.head,
            home.root.display()
        );
        std::fs::write(home.root.join("records").join(TASK).join("gate.json"), record).unwrap();

        let output = home.check(TASK);

        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }

    #[test]
    fn board_done_check_falls_back_to_the_task_copy_when_the_records_directory_is_unreadable() {
        use std::os::unix::fs::PermissionsExt;
        let home = Home::new();
        let head = home.head.clone();
        home.record_gate(&head, "clean", "passed");
        let records = home.root.join("records").join(TASK);
        std::fs::create_dir_all(&records).unwrap();
        std::fs::write(records.join("gate.json"), "{}").unwrap();
        std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o000)).unwrap();

        let output = home.check(TASK);

        std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }
}
