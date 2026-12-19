//! The security check of an approved pull request in a real daemon: a team whose member's work is reviewed by two
//! reviewers, both approving, and then by the security checker. With `check = "always"` the pull request is merged when
//! the checker answers `PASS`; with the check off, nothing runs as the checker and the pull request is merged after the
//! two approvals as before. The world is a process world, as in `killed_daemon_all_jobs.rs`: a temporary `AGENTS_HOME`,
//! the stand-in CLI `team-cli.sh` for every agent, the real `agentbus`, and the fake GitHub of the daemon's own tests.

/// The fake GitHub of the round tests, read from where it is: it serves the routes the harness uses and merges into a bare
/// repository. Most of its controls are for tests that are not here.
#[cfg(test)]
#[path = "../src/daemon/owner/rounds/tests/fake_github.rs"]
#[expect(
    dead_code,
    reason = "the fake serves many tests; this one uses its start, its address and its account"
)]
mod fake_github;

#[cfg(test)]
mod security_check_process {
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use rustix::process::{Pid, Signal};

    use super::fake_github::{ACCOUNT, FakeGitHub};

    /// The longest any wait of this test lasts.
    const PATIENCE: Duration = Duration::from_secs(90);

    /// The task list of the team: one item, for the member.
    const LIST: &str = "Write the guide.\n\n1. Guide\n[ ] 1.1 The walkthrough\n    Write it.\n";

    /// The plan of the member: its one step is done, and the step names the requirement of the item, so the daemon accepts
    /// the run's `STATUS: DONE`.
    const MEMBER_PLAN: &str = "\
Write the walkthrough of the guide.

1. Draft
[x] 1.1 Write the walkthrough
    Files: README.md
    For: R1
    Check: exists README.md
";

    /// The plan of the lead: its one step is done once the member's item is integrated.
    const LEAD_PLAN: &str = "\
Integrate the work of the item.

1. Integration
[x] 1.1 Integrate the member's branch
    Files: README.md
    For: R1
    Check: exists README.md
";

    /// The threat document the checker reads: the daemon copies it into the checker's task directory before the run.
    const THREATS: &str = "# Threats\n\nA change that widens what an agent can do needs a full read.\n";

    /// The `agentbus` built from `agentbus/`, once for this file.
    fn agentbus_binary() -> &'static Path {
        static BINARY: OnceLock<PathBuf> = OnceLock::new();
        BINARY.get_or_init(|| {
            // `cargo nextest` runs one process per test: the gate builds the bus once and names it here.
            if let Some(prebuilt) = std::env::var_os("AGENTBUS_UNDER_TEST") {
                let binary = PathBuf::from(prebuilt);
                assert!(
                    binary.exists(),
                    "AGENTBUS_UNDER_TEST names {binary:?}, which does not exist"
                );
                return binary;
            }
            let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agentbus");
            let binary = Path::new(env!("CARGO_TARGET_TMPDIR")).join("agentbus-under-test-of-security-check");
            let built = Command::new("go")
                .arg("build")
                .arg("-o")
                .arg(&binary)
                .arg(".")
                .current_dir(&source)
                .output()
                .unwrap();
            assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
            binary
        })
    }

    /// Runs git for the setup of a test and asserts that it succeeded.
    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// The text of a command's stdout as the tests compare it.
    fn stdout(output: &Output) -> String {
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Calls `check` until it returns true, for at most [`PATIENCE`].
    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The fake GitHub, served by the runtime of a thread of its own: the test thread blocks while it waits, and the daemon
    /// calls the fake all that time.
    struct Github {
        stop: Option<tokio::sync::oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Github {
        /// Starts the fake for the repository whose remote is the bare repository `origin`; its base URL is the second value.
        fn start(origin: &Path) -> (Self, String) {
            let (found, wait) = std::sync::mpsc::channel();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let origin = origin.to_owned();
            let thread = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let fake = FakeGitHub::start(&origin).await.unwrap();
                    found.send(fake.url()).unwrap();
                    stopped.await.unwrap();
                });
            });
            let url = wait.recv().unwrap();
            (
                Self {
                    stop: Some(stop),
                    thread: Some(thread),
                },
                url,
            )
        }
    }

    impl Drop for Github {
        fn drop(&mut self) {
            if let (Some(stop), Some(thread)) = (self.stop.take(), self.thread.take()) {
                stop.send(()).unwrap();
                thread.join().unwrap();
            }
        }
    }

    /// A home with a scratch repository `example` whose remote the fake GitHub serves, a lead and a member of one team, two
    /// reviewers that approve, and a security checker; the daemon is started by [`World::start`].
    struct World {
        _dir: tempfile::TempDir,
        home: PathBuf,
        repo: PathBuf,
        origin: PathBuf,
        daemon: Option<Child>,
        _github: Github,
    }

    impl World {
        /// A world whose configuration holds `security` as its `[security]` table, or no such table for `None`.
        fn new(security: Option<&str>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let home = root.join("home");
            std::fs::create_dir(&home).unwrap();
            let origin = root.join("octo/example.git");
            std::fs::create_dir_all(&origin).unwrap();
            git(&origin, &["init", "-q", "--bare", "-b", "main"]);
            let repo = root.join("example");
            std::fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
            std::fs::write(repo.join("README.md"), "Hello\n").unwrap();
            std::fs::write(repo.join("list.md"), LIST).unwrap();
            git(&repo, &["add", "README.md"]);
            git(&repo, &["commit", "-q", "-m", "First"]);
            git(&repo, &["push", "-q", "origin", "main"]);
            let (github, url) = Github::start(&origin);
            let mut config = String::new();
            // Every investigator answers both kinds of prompt: an approval as a reviewer and a `PASS` as the checker. Which two
            // of them review and which one checks is then the daemon's choice, not the test's.
            for (name, kind, scenario) in [
                ("inv-r1", "investigators", "security-verdict:PASS"),
                ("inv-r2", "investigators", "security-verdict:PASS"),
                ("inv-sec", "investigators", "security-verdict:PASS"),
                ("claude-lead", "agents", "plan-sleep:lead,integrate-step:1.1"),
                ("claude-1", "agents", "work,plan-done:walk"),
            ] {
                write!(
                    config,
                    "[{kind}.{name}]\ncli = \"claude\"\nargs = [\"--scenario\", \"{scenario}\", \"--as\", \"{name}\", \
                     \"--bus-bin\", \"{bus}\", \"--bus-dir\", \"{home}/bus\", \"--home\", \"{home}\"]\n",
                    bus = agentbus_binary().display(),
                    home = home.display(),
                )
                .unwrap();
            }
            write!(config,
                "[tiers]\nnormal = [\"claude-lead\", \"claude-1\"]\n[binaries]\nclaude = \"{}\"\n\
                 agentbus = \"{}\"\n[github]\napi_base = \"{url}\"\ntrusted_accounts = [\"{ACCOUNT}\"]\n\
                 [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n[disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team-cli.sh").display(),
                agentbus_binary().display(),
            )
            .unwrap();
            if let Some(table) = security {
                config.push_str(table);
            }
            std::fs::write(home.join("agents.toml"), config).unwrap();
            let secrets = home.join("secrets.toml");
            std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
            std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
            std::fs::create_dir_all(home.join("fake-plans")).unwrap();
            std::fs::write(home.join("fake-plans/walk.md"), format!("{MEMBER_PLAN}\n")).unwrap();
            std::fs::write(home.join("fake-plans/lead.md"), format!("{LEAD_PLAN}\n")).unwrap();
            std::fs::create_dir_all(home.join("security")).unwrap();
            std::fs::write(home.join("security/security-threats.md"), THREATS).unwrap();
            Self {
                _dir: dir,
                home,
                repo,
                origin,
                daemon: None,
                _github: github,
            }
        }

        /// Starts the daemon and waits until its socket exists.
        fn start(&mut self) {
            let socket = self.home.join("agent.sock");
            let daemon = self
                .command()
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            self.daemon = Some(daemon);
            eventually("the socket", || socket.exists());
        }

        /// Ends the daemon with `signal` and waits for it to end.
        fn end(&mut self, signal: Signal) {
            if let Some(mut daemon) = self.daemon.take() {
                let pid = Pid::from_raw(i32::try_from(daemon.id()).unwrap()).unwrap();
                rustix::process::kill_process(pid, signal).unwrap();
                daemon.wait().unwrap();
            }
        }

        /// The `agent` binary in the scratch repository, in this home.
        fn command(&self) -> Command {
            let mut agent = Command::new(env!("CARGO_BIN_EXE_agent"));
            agent.current_dir(&self.repo).env("AGENTS_HOME", &self.home);
            agent
        }

        /// Starts the team: the lead coordinates the member's item, and the daemon merges the pull request when it is done.
        fn run(&self) {
            let output = self
                .command()
                .args([
                    "run",
                    "claude-lead",
                    "claude-1",
                    "--coordinator",
                    "claude-lead",
                    "-f",
                    "list.md",
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }

        /// The commit the branch `main` of the bare repository points at.
        fn origin_main(&self) -> String {
            let output = Command::new("git")
                .arg("--git-dir")
                .arg(&self.origin)
                .args(["rev-parse", "main"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            stdout(&output).trim().to_owned()
        }

        /// How many runs of the security checker the stand-in CLI has made: one line of `security-runs.txt` for each.
        fn checker_runs(&self) -> usize {
            match std::fs::read_to_string(self.home.join("security-runs.txt")) {
                Ok(text) => text.lines().count(),
                // No run has written its line yet: the file is created by the first run of the checker.
                Err(_) => 0,
            }
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            self.end(Signal::TERM);
        }
    }

    #[test]
    fn a_pass_merges_the_pull_request() {
        let mut world = World::new(Some("\n[security]\ncheck = \"always\"\n"));
        world.start();
        let before = world.origin_main();
        world.run();
        eventually("the pull request merged into main", || world.origin_main() != before);
        assert_eq!(
            world.checker_runs(),
            1,
            "the checker runs once, for the one approved tip"
        );
    }

    #[test]
    fn check_off_merges_as_before() {
        let mut world = World::new(None);
        world.start();
        let before = world.origin_main();
        world.run();
        eventually("the pull request merged into main", || world.origin_main() != before);
        assert_eq!(world.checker_runs(), 0, "no checker runs with the check off");
    }

    #[test]
    fn a_new_tip_after_a_fix_pass_gets_a_new_check() {
        let mut world = World::new(Some("\n[security]\ncheck = \"always\"\n"));
        let config_path = world.home.join("agents.toml");
        let config = std::fs::read_to_string(&config_path).unwrap();
        let config = config
            .replace("\"security-verdict:PASS\"", "\"security-block-once\"")
            .replace(
                "\"plan-sleep:lead,integrate-step:1.1\"",
                "\"plan-sleep:lead,integrate-step:1.1,fix-script:check-fix\"",
            );
        assert!(config.contains("security-block-once"), "{config}");
        assert!(config.contains("fix-script:check-fix"), "{config}");
        std::fs::write(&config_path, config).unwrap();
        std::fs::create_dir_all(world.home.join("fake-scripts")).unwrap();
        std::fs::write(
            world.home.join("fake-scripts/check-fix.sh"),
            "#!/usr/bin/env bash\nset -eu\ngrep -qF 'crates/agent/src/x.rs:12' .fake-prompt-3\necho fixed > fix.txt\ngit add fix.txt\ngit -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m 'Fix the security finding' -m 'Step: 1.1'\n",
        )
        .unwrap();
        world.start();
        let before = world.origin_main();
        world.run();
        eventually("the pull request merged into main after the fix pass", || {
            world.origin_main() != before
        });
        assert_eq!(
            world.checker_runs(),
            2,
            "the checker runs for the approved tip, blocks, and runs again for the fixed tip"
        );
    }
}
