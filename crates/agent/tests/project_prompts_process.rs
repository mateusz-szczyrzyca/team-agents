//! The daemon's handling of `[repo.prompts]`: named rule files under `rules/<repo>/` are copied with the rules
//! file into `run-config/rules/<repo>/`, stale copies are removed, and a named file that is missing or not UTF-8
//! refuses the start.

#[cfg(test)]
mod project_prompts_process {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use rustix::process::{Pid, Signal};

    const PATIENCE: Duration = Duration::from_secs(30);

    const CONFIG: &str = r#"
[agents.claude-1]
cli = "claude"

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

    struct Daemon(Option<Child>);

    impl Daemon {
        fn new(child: Child) -> Self {
            Self(Some(child))
        }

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
        let deadline = Instant::now() + PATIENCE;
        while !socket.exists() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the socket of the daemon"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        daemon
    }

    #[test]
    fn the_daemon_copies_named_rule_files_and_removes_stale_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("agents.toml"), CONFIG);
        write(
            &root.join("rules/a.toml"),
            "[repo.prompts]\ndeveloper_rules = \"dev.md\"\nreviewer_rules = \"review.md\"\n",
        );
        write(&root.join("rules/a/dev.md"), "Developer rules {{kept}}\n");
        write(&root.join("rules/a/review.md"), "Reviewer rules\n");

        let daemon = start_daemon(root);
        let dev_copy = root.join("run-config/rules/a/dev.md");
        let review_copy = root.join("run-config/rules/a/review.md");
        assert_eq!(
            std::fs::read_to_string(&dev_copy).unwrap(),
            "Developer rules {{kept}}\n"
        );
        assert_eq!(std::fs::read_to_string(&review_copy).unwrap(), "Reviewer rules\n");
        assert!(daemon.stop().success());

        write(
            &root.join("rules/a.toml"),
            "[repo.prompts]\ndeveloper_rules = \"dev.md\"\n",
        );
        let daemon = start_daemon(root);
        assert!(dev_copy.is_file(), "the named file copy must remain");
        assert!(!review_copy.exists(), "a stale named file copy must be removed");
        assert!(daemon.stop().success());
    }

    #[test]
    fn a_repository_named_like_a_rules_file_restarts_with_named_rule_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            &root.join("agents.toml"),
            &format!("{CONFIG}\n[repos.\"example.toml\"]\nbase_branch = \"main\"\ngate = [\"true\"]\n"),
        );
        write(
            &root.join("rules/example.toml.toml"),
            "[repo.prompts]\ndeveloper_rules = \"dev.md\"\n",
        );
        write(&root.join("rules/example.toml/dev.md"), "Example rules\n");
        let rules_copy = root.join("run-config/rules/example.toml.toml");
        let named_copy = root.join("run-config/rules/example.toml/dev.md");

        let daemon = start_daemon(root);
        assert_eq!(
            std::fs::read_to_string(&rules_copy).unwrap(),
            "[repo.prompts]\ndeveloper_rules = \"dev.md\"\n"
        );
        assert_eq!(std::fs::read_to_string(&named_copy).unwrap(), "Example rules\n");
        assert!(daemon.stop().success());

        let daemon = start_daemon(root);
        assert_eq!(
            std::fs::read_to_string(&rules_copy).unwrap(),
            "[repo.prompts]\ndeveloper_rules = \"dev.md\"\n"
        );
        assert_eq!(std::fs::read_to_string(&named_copy).unwrap(), "Example rules\n");
        assert!(daemon.stop().success());
    }

    #[test]
    fn the_daemon_refuses_a_missing_or_non_utf8_named_rule_file() {
        for (label, bytes) in [("missing", None), ("non-utf8", Some(vec![0xff, 0xfe]))] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            write(&root.join("agents.toml"), CONFIG);
            write(
                &root.join("rules/a.toml"),
                "[repo.prompts]\ndeveloper_rules = \"dev.md\"\n",
            );
            if let Some(bytes) = bytes {
                let path = root.join("rules/a/dev.md");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, bytes).unwrap();
            }
            let stderr = root.join("daemon.stderr");
            let mut child = Command::new(env!("CARGO_BIN_EXE_agent"))
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(prompts())
                .env("AGENTS_HOME", root)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(std::fs::File::create(&stderr).unwrap()))
                .spawn()
                .unwrap();
            let socket = root.join("agent.sock");
            let deadline = Instant::now() + PATIENCE;
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if socket.exists() {
                    let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
                    rustix::process::kill_process(pid, Signal::KILL).unwrap();
                    child.wait().unwrap();
                    panic!("{label}: the daemon started despite a broken named rule file");
                }
                assert!(
                    Instant::now() < deadline,
                    "{label}: timed out waiting for the daemon to fail"
                );
                std::thread::sleep(Duration::from_millis(20));
            };
            assert!(!status.success(), "{label}: daemon must refuse the start");
            let text = std::fs::read_to_string(&stderr).unwrap_or_default();
            assert!(text.contains("dev.md"), "{label}: stderr: {text}");
            assert!(
                text.contains("developer_rules") || text.contains("file"),
                "{label}: stderr: {text}"
            );
        }
    }

    fn daemon_refuses_follow_up_file(label: &str, bytes: Option<Vec<u8>>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("agents.toml"), CONFIG);
        write(
            &root.join("rules/a.toml"),
            "[repo.stages]\nbefore_task_closes = [{ name = \"build-pdf\", run = [\"make\", \"pdf\"], on_fail = \"follow_up_task\", follow_up = \"fix.md\" }]\n",
        );
        if let Some(bytes) = bytes {
            let path = root.join("rules/a/fix.md");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
        }
        let stderr = root.join("daemon.stderr");
        let mut child = Command::new(env!("CARGO_BIN_EXE_agent"))
            .arg("daemon")
            .arg("--prompts-dir")
            .arg(prompts())
            .env("AGENTS_HOME", root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(std::fs::File::create(&stderr).unwrap()))
            .spawn()
            .unwrap();
        let socket = root.join("agent.sock");
        let deadline = Instant::now() + PATIENCE;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if socket.exists() {
                let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
                rustix::process::kill_process(pid, Signal::KILL).unwrap();
                child.wait().unwrap();
                panic!("{label}: the daemon started despite a broken follow_up file");
            }
            assert!(
                Instant::now() < deadline,
                "{label}: timed out waiting for the daemon to fail"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(!status.success(), "{label}: daemon must refuse the start");
        let text = std::fs::read_to_string(&stderr).unwrap_or_default();
        assert!(text.contains("rules/a/fix.md"), "{label}: stderr: {text}");
    }

    #[test]
    fn a_missing_follow_up_file_stops_the_daemon_at_start() {
        daemon_refuses_follow_up_file("missing", None);
    }

    #[test]
    fn a_non_utf8_follow_up_file_stops_the_daemon_at_start() {
        daemon_refuses_follow_up_file("non-utf8", Some(vec![0xff, 0xfe]));
    }

    #[test]
    fn the_daemon_copies_a_follow_up_file_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("agents.toml"), CONFIG);
        write(
            &root.join("rules/a.toml"),
            "[repo.stages]\nbefore_task_closes = [{ name = \"site\", run = [\"sh\", \"tools/site-up.sh\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n",
        );
        let content = "Fix the site {{not_a_variable}}\n";
        write(&root.join("rules/a/fix-site.md"), content);

        let daemon = start_daemon(root);
        let copy = root.join("run-config/rules/a/fix-site.md");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), content);
        assert!(daemon.stop().success());
    }

    #[test]
    fn missing_and_non_utf8_follow_up_files_report_different_errors() {
        fn start_stderr(bytes: Option<Vec<u8>>) -> String {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            write(&root.join("agents.toml"), CONFIG);
            write(
                &root.join("rules/a.toml"),
                "[repo.stages]\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n",
            );
            if let Some(bytes) = bytes {
                let path = root.join("rules/a/fix-site.md");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, bytes).unwrap();
            }
            let stderr = root.join("daemon.stderr");
            let mut child = Command::new(env!("CARGO_BIN_EXE_agent"))
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(prompts())
                .env("AGENTS_HOME", root)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(std::fs::File::create(&stderr).unwrap()))
                .spawn()
                .unwrap();
            let socket = root.join("agent.sock");
            let deadline = Instant::now() + PATIENCE;
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if socket.exists() {
                    let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
                    rustix::process::kill_process(pid, Signal::KILL).unwrap();
                    child.wait().unwrap();
                    panic!("the daemon started despite a broken follow_up file");
                }
                assert!(Instant::now() < deadline, "timed out waiting for the daemon to fail");
                std::thread::sleep(Duration::from_millis(20));
            };
            assert!(!status.success(), "the daemon must refuse the start");
            std::fs::read_to_string(&stderr).unwrap_or_default()
        }

        let missing = start_stderr(None);
        assert!(missing.contains("does not exist"), "{missing}");
        let not_utf8 = start_stderr(Some(vec![0xff, 0xfe]));
        assert!(not_utf8.contains("not UTF-8"), "{not_utf8}");
        assert_ne!(missing, not_utf8);
    }
}
