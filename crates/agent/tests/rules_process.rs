//! The daemon's copies of the repository rules files and the delegation check's repository-specific rules, end to end
//! with the built `agent` binary and a temporary `AGENTS_HOME`.

#[cfg(test)]
mod rules_process {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use rustix::process::{Pid, Signal};

    /// The longest any wait of these tests lasts.
    const PATIENCE: Duration = Duration::from_secs(30);

    const CONFIG: &str = r#"
[agents.claude-1]
cli = "claude"

[investigators.inv-opus]
cli = "claude"
model = "opus"

[plan]
bounces = 0

[tiers]
normal = ["claude-1"]

[repos.a]
base_branch = "main"
gate = ["true"]

[repos.b]
base_branch = "main"
gate = ["true"]

[disk]
low_free_gb = 0
min_free_gb = 0
"#;

    const PLAN: &str = "\
Publish the guide.

1. Draft
[>] 1.1 Write the walkthrough
    Files: docs/guide.md
    Check: exists docs/guide.md
";

    /// A child process that is killed and waited for when dropped.
    struct Daemon(Option<Child>);

    impl Daemon {
        /// Guards `child`.
        fn new(child: Child) -> Self {
            Self(Some(child))
        }

        /// Waits for the daemon to end after SIGTERM and returns its exit status.
        fn stop(mut self) -> std::process::ExitStatus {
            let child = self.0.as_mut().expect("the daemon child");
            let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
            rustix::process::kill_process(pid, Signal::TERM).unwrap();
            let deadline = Instant::now() + PATIENCE;
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    self.0 = None;
                    return status;
                }
                assert!(Instant::now() < deadline, "the daemon did not end after SIGTERM");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            let Some(child) = self.0.as_mut() else {
                return;
            };
            if let Err(error) = child.kill() {
                eprintln!("the daemon of a test was not killed: {error}");
            }
            if let Err(error) = child.wait() {
                eprintln!("the daemon of a test was not waited for: {error}");
            }
        }
    }

    fn prompts() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts")
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn start_daemon(root: &Path) -> Daemon {
        let child = Command::new(env!("CARGO_BIN_EXE_agent"))
            .arg("daemon")
            .arg("--prompts-dir")
            .arg(prompts())
            .env("AGENTS_HOME", root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Daemon::new(child);
        let socket = root.join("agent.sock");
        eventually("the socket of the daemon", || socket.exists());
        daemon
    }

    fn run_delegation_check(root: &Path, plan: &Path) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_agent"))
            .args(["_delegation-check", "--plan"])
            .arg(plan)
            .args([
                "--for",
                "1.1",
                "--files",
                "docs/guide.md",
                "--check",
                "cargo test",
                "--do",
                "Run the tests.",
            ])
            .env("AGENTS_HOME", root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "delegation check failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn the_daemon_writes_rules_copies_at_start_and_removes_a_stale_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("agents.toml"), CONFIG);
        write(&root.join("rules/a.toml"), "[limits]\nround_minutes = 30\n");
        write(&root.join("rules/b.toml"), "[limits]\nround_minutes = 40\n");

        let daemon = start_daemon(root);
        let copy_a = root.join("run-config/rules/a.toml");
        let copy_b = root.join("run-config/rules/b.toml");
        assert_eq!(
            std::fs::read_to_string(&copy_a).unwrap(),
            "[limits]\nround_minutes = 30\n"
        );
        assert_eq!(
            std::fs::read_to_string(&copy_b).unwrap(),
            "[limits]\nround_minutes = 40\n"
        );
        assert!(daemon.stop().success());

        std::fs::remove_file(root.join("rules/a.toml")).unwrap();
        let daemon = start_daemon(root);
        assert!(!copy_a.exists(), "a stale rules copy must be removed");
        assert_eq!(
            std::fs::read_to_string(&copy_b).unwrap(),
            "[limits]\nround_minutes = 40\n"
        );
        assert!(daemon.stop().success());
    }

    #[test]
    fn the_delegation_check_reads_the_rules_of_the_plans_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("agents.toml"), CONFIG);
        write(&root.join("rules/a.toml"), "[plan]\ncheck_refuse = [\"cargo test\"]\n");
        let plan_a = root.join("worktrees/a/task-20261220-010000-abcd/.agent/plan.md");
        let plan_b = root.join("worktrees/b/task-20261220-010001-abcd/.agent/plan.md");
        write(&plan_a, PLAN);
        write(&plan_b, PLAN);

        let refused = run_delegation_check(root, &plan_a);
        assert_eq!(refused.lines().next(), Some("REFUSED CHECK-REFUSED"), "{refused}");
        let accepted = run_delegation_check(root, &plan_b);
        assert_eq!(accepted.lines().next(), Some("ACCEPTED"), "{accepted}");
    }
}
