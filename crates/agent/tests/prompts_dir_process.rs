//! Process tests for `AGENTS_PROMPTS_DIR` across `agent daemon`, in-run `agent guard-commit`, and `agent checkpoints`.

#[cfg(test)]
#[path = "support/daemon_output.rs"]
mod daemon_output;

#[cfg(test)]
mod prompts_dir_process {
    use crate::daemon_output::{self, DaemonOutputFiles};
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::time::{Duration, Instant};

    use agent_core::history::{HistoryEvent, Record};
    use agent_runtime::history::Reader;
    use rustix::process::{Pid, Signal};

    /// Maximum time any wait in these tests may take.
    const PATIENCE: Duration = Duration::from_secs(60);

    /// Fake-CLI script: records the inherited `AGENTS_PROMPTS_DIR`, creates a plan with `For:` lines, verifies that a
    /// commit without `Step:` is refused by `agent guard-commit`, then makes a commit with `Step: 1.1` that passes.
    const GUARD_SCRIPT: &str = "set -eu\n\
        sig=\"$SIGNALS\"\n\
        printf '%s\\n' \"${AGENTS_PROMPTS_DIR:-<unset>}\" > \"$sig/seen-prompts-dir\"\n\
        mkdir -p .agent\n\
        printf 'Verify AGENTS_PROMPTS_DIR in a run.\\n\\n1. Work\\n[x] 1.1 Write work\\n    For: R1\\n' > .agent/plan.md\n\
        printf 'work\\n' > work.txt\n\
        git add work.txt\n\
        set +e\n\
        git -c commit.gpgsign=false commit -q -m 'Missing step trailer' 2>\"$sig/refused-stderr\"\n\
        rc=$?\n\
        set -e\n\
        printf '%s\\n' \"$rc\" > \"$sig/refused-status\"\n\
        set +e\n\
        git -c commit.gpgsign=false commit -q -m 'Add work' -m 'Step: 1.1' 2>\"$sig/accepted-stderr\"\n\
        rc2=$?\n\
        set -e\n\
        printf '%s\\n' \"$rc2\" > \"$sig/accepted-status\"\n\
        git rev-parse HEAD > \"$sig/committed-head\"\n\
        touch \"$sig/committed\"\n";

    /// The `agent` binary built by Cargo.
    fn agent() -> Command {
        Command::new(env!("CARGO_BIN_EXE_agent"))
    }

    /// The repository's canonical `prompts/` directory.
    fn repo_prompts_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../prompts")
            .canonicalize()
            .unwrap()
    }

    /// A fixture file under `crates/agent/tests/fixtures/`.
    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
    }

    /// Runs `git` in `dir` with an isolated fixture identity and returns its trimmed stdout.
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
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Polls `check` until it returns `true`, panicking after [`PATIENCE`].
    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A temporary `AGENTS_HOME` without `prompts/`, a scratch git repository, and an optional running daemon.
    struct World {
        /// Keeps the temporary directory alive for the duration of the test.
        _dir: tempfile::TempDir,
        /// The temporary `AGENTS_HOME` (never contains `prompts/`).
        home: PathBuf,
        /// The scratch git repository `example`.
        repo: PathBuf,
        /// Directory where the fake CLI script writes its observations.
        signals: PathBuf,
        /// Running daemon child process, stopped on drop.
        daemon: Option<Child>,
    }

    impl World {
        /// Builds a temporary `AGENTS_HOME` without `prompts/` and a scratch repository `example`.
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let home = root.join("home");
            let signals = root.join("signals");
            std::fs::create_dir_all(home.join("fake-scripts")).unwrap();
            std::fs::create_dir(&signals).unwrap();
            std::fs::write(
                home.join("fake-scripts/guard_work.sh"),
                GUARD_SCRIPT.replace("$SIGNALS", &signals.display().to_string()),
            )
            .unwrap();
            let mut config = String::new();
            for (table, name, scenario) in [
                ("agents", "claude-1", "script:guard_work"),
                ("investigators", "inv-opus", "sleep"),
                ("investigators", "inv-codex", "sleep"),
            ] {
                write!(
                    config,
                    "[{table}.{name}]\ncli = \"claude\"\nargs = [\"--scenario\", \"{scenario}\", \"--as\", \"{name}\", \"--home\", \"{}\"]\n",
                    home.display()
                )
                .unwrap();
            }
            write!(
                config,
                "[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n\
                 [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
                 [repos.example.checks]\ntest_paths = [\"tests/\"]\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                fixture("team-cli.sh").display(),
            )
            .unwrap();
            std::fs::write(home.join("agents.toml"), config).unwrap();
            assert!(!home.join("prompts").exists(), "test home must not contain prompts/");

            let repo = root.join("example");
            std::fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            let origin = root.join("remote/example.git");
            std::fs::create_dir_all(&origin).unwrap();
            git(&origin, &["init", "-q", "--bare", "-b", "main"]);
            git(
                &repo,
                &[
                    "config",
                    &format!("url.{}.insteadOf", origin.to_str().unwrap()),
                    "https://example.com/org/example.git",
                ],
            );
            git(
                &repo,
                &["remote", "add", "origin", "https://example.com/org/example.git"],
            );
            std::fs::write(repo.join("README.md"), "Hello\n").unwrap();
            git(&repo, &["add", "README.md"]);
            git(&repo, &["commit", "-q", "-m", "First"]);
            git(&repo, &["push", "-q", "origin", "main"]);

            Self {
                _dir: dir,
                home,
                repo,
                signals,
                daemon: None,
            }
        }

        /// Starts `agent daemon` with optional `--prompts-dir` and `AGENTS_PROMPTS_DIR` and waits for `agent.sock`.
        fn start_daemon(&mut self, cli_prompts_dir: Option<&Path>, env_prompts_dir: Option<&Path>) {
            let mut cmd = agent();
            cmd.arg("daemon");
            if let Some(dir) = cli_prompts_dir {
                cmd.arg("--prompts-dir").arg(dir);
            }
            cmd.env("AGENTS_HOME", &self.home);
            match env_prompts_dir {
                Some(dir) => {
                    cmd.env("AGENTS_PROMPTS_DIR", dir);
                }
                None => {
                    cmd.env_remove("AGENTS_PROMPTS_DIR");
                }
            }
            cmd.stdin(Stdio::null()).daemon_output_in(&self.home);
            let mut daemon = cmd.spawn().unwrap();
            let socket = self.home.join("agent.sock");
            let deadline = Instant::now() + PATIENCE;
            while !socket.exists() {
                if let Some(status) = daemon.try_wait().unwrap() {
                    let output = daemon_output::wait(daemon, &self.home);
                    panic!(
                        "daemon exited with {status} before socket appeared: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                assert!(Instant::now() < deadline, "timed out waiting for daemon socket");
                std::thread::sleep(Duration::from_millis(10));
            }
            self.daemon = Some(daemon);
        }

        /// Starts `agent daemon` in `cwd` with optional `--prompts-dir` and `AGENTS_PROMPTS_DIR` and waits for `agent.sock`.
        fn start_daemon_in(&mut self, cwd: &Path, cli_prompts_dir: Option<&Path>, env_prompts_dir: Option<&Path>) {
            let mut cmd = agent();
            cmd.arg("daemon").current_dir(cwd);
            if let Some(dir) = cli_prompts_dir {
                cmd.arg("--prompts-dir").arg(dir);
            }
            cmd.env("AGENTS_HOME", &self.home);
            match env_prompts_dir {
                Some(dir) => {
                    cmd.env("AGENTS_PROMPTS_DIR", dir);
                }
                None => {
                    cmd.env_remove("AGENTS_PROMPTS_DIR");
                }
            }
            cmd.stdin(Stdio::null()).daemon_output_in(&self.home);
            let mut daemon = cmd.spawn().unwrap();
            let socket = self.home.join("agent.sock");
            let deadline = Instant::now() + PATIENCE;
            while !socket.exists() {
                if let Some(status) = daemon.try_wait().unwrap() {
                    let output = daemon_output::wait(daemon, &self.home);
                    panic!(
                        "daemon exited with {status} before socket appeared: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                assert!(Instant::now() < deadline, "timed out waiting for daemon socket");
                std::thread::sleep(Duration::from_millis(10));
            }
            self.daemon = Some(daemon);
        }

        /// Stops the running daemon cleanly with SIGTERM.
        fn stop_daemon(&mut self) {
            if let Some(mut daemon) = self.daemon.take() {
                let pid = Pid::from_raw(i32::try_from(daemon.id()).unwrap()).unwrap();
                rustix::process::kill_process(pid, Signal::TERM).unwrap();
                daemon.wait().unwrap();
            }
        }

        /// Runs `agent` with `args` in the scratch repository and an optional `AGENTS_PROMPTS_DIR`.
        fn run_agent(&self, args: &[&str], env_prompts_dir: Option<&Path>) -> Output {
            let mut cmd = agent();
            cmd.args(args).current_dir(&self.repo).env("AGENTS_HOME", &self.home);
            match env_prompts_dir {
                Some(dir) => {
                    cmd.env("AGENTS_PROMPTS_DIR", dir);
                }
                None => {
                    cmd.env_remove("AGENTS_PROMPTS_DIR");
                }
            }
            cmd.output().unwrap()
        }

        /// Reads a signal file written by the fake CLI script.
        fn signal_text(&self, name: &str) -> String {
            std::fs::read_to_string(self.signals.join(name))
                .unwrap()
                .trim()
                .to_owned()
        }

        /// Returns the task id of the first checkpoint recorded in `history.db`, if any.
        fn first_checkpoint_task(&self) -> Option<String> {
            let reader = Reader::open(&self.home.join("history.db")).ok()?;
            for team in reader.teams().ok()? {
                for stored in reader.team_records(&team.value.team).ok()? {
                    if let Record::Event(event) = stored.record
                        && let HistoryEvent::Checkpoint { task, .. } = event.event
                    {
                        return Some(task.to_string());
                    }
                }
            }
            None
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            self.stop_daemon();
        }
    }

    #[test]
    fn daemon_with_agents_prompts_dir_runs_task_whose_commit_passes_guard() {
        let mut world = World::new();
        let prompts = repo_prompts_dir();
        world.start_daemon(None, Some(&prompts));

        let output = world.run_agent(&["run", "claude-1", "Do the work."], Some(&prompts));
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

        let committed = world.signals.join("committed");
        eventually("the fake CLI commit to pass the guard", || committed.exists());

        assert_eq!(world.signal_text("seen-prompts-dir"), prompts.display().to_string());
        assert_ne!(
            world.signal_text("refused-status"),
            "0",
            "commit without Step trailer must be refused by guard-commit"
        );
        let refused_stderr = world.signal_text("refused-stderr");
        assert!(
            !refused_stderr.contains("was not judged"),
            "guard-commit should load prompts from AGENTS_PROMPTS_DIR rather than failing open: {refused_stderr}"
        );
        assert_eq!(
            world.signal_text("accepted-status"),
            "0",
            "guarded commit with Step trailer must succeed: {}",
            world.signal_text("accepted-stderr")
        );
        assert!(
            !world.signal_text("committed-head").is_empty(),
            "guarded commit with Step trailer must produce a commit"
        );
        assert!(!world.home.join("prompts").exists());
    }

    #[test]
    fn daemon_prompts_dir_flag_overrides_agents_prompts_dir_and_propagates_to_runs() {
        let mut world = World::new();
        let prompts = repo_prompts_dir();
        let ignored_env = world.home.join("nonexistent-env-prompts");
        world.start_daemon(Some(&prompts), Some(&ignored_env));

        let output = world.run_agent(&["run", "claude-1", "Do the work."], Some(&ignored_env));
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

        let committed = world.signals.join("committed");
        eventually("the fake CLI commit to pass the guard", || committed.exists());

        assert_eq!(world.signal_text("seen-prompts-dir"), prompts.display().to_string());
        assert_ne!(world.signal_text("refused-status"), "0");
        assert_eq!(
            world.signal_text("accepted-status"),
            "0",
            "guarded commit with Step trailer must succeed: {}",
            world.signal_text("accepted-stderr")
        );
    }

    #[test]
    fn checkpoints_show_uses_agents_prompts_dir_when_home_has_no_prompts() {
        let mut world = World::new();
        let prompts = repo_prompts_dir();
        world.start_daemon(None, Some(&prompts));

        let output = world.run_agent(&["run", "claude-1", "Do the work."], Some(&prompts));
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

        let mut task_id = None;
        eventually("a recorded checkpoint", || {
            task_id = world.first_checkpoint_task();
            task_id.is_some()
        });
        let task_id = task_id.unwrap();
        world.stop_daemon();

        let show = world.run_agent(&["checkpoints", &task_id, "--show", "1"], Some(&prompts));
        assert!(
            show.status.success(),
            "agent checkpoints --show failed: {}",
            String::from_utf8_lossy(&show.stderr)
        );
        assert!(
            !String::from_utf8_lossy(&show.stdout).trim().is_empty(),
            "agent checkpoints --show should render the checkpoint using AGENTS_PROMPTS_DIR"
        );
    }

    #[test]
    fn relative_agents_prompts_dir_is_refused_by_daemon_and_checkpoints() {
        let world = World::new();
        let relative = Path::new("relative/prompts");

        let daemon_out = world.run_agent(&["daemon"], Some(relative));
        assert!(
            !daemon_out.status.success(),
            "daemon must refuse relative AGENTS_PROMPTS_DIR"
        );
        let daemon_err = String::from_utf8_lossy(&daemon_out.stderr);
        assert!(
            daemon_err.contains("AGENTS_PROMPTS_DIR"),
            "daemon error must name AGENTS_PROMPTS_DIR, got: {daemon_err}"
        );

        let cp_out = world.run_agent(
            &["checkpoints", "task-20261209-000000-aaaa", "--show", "1"],
            Some(relative),
        );
        assert!(
            !cp_out.status.success(),
            "checkpoints must refuse relative AGENTS_PROMPTS_DIR"
        );
        let cp_err = String::from_utf8_lossy(&cp_out.stderr);
        assert!(
            cp_err.contains("AGENTS_PROMPTS_DIR"),
            "checkpoints error must name AGENTS_PROMPTS_DIR, got: {cp_err}"
        );
    }

    #[test]
    fn daemon_relative_prompts_dir_flag_is_resolved_to_absolute_and_enforces_guard() {
        let mut world = World::new();
        let prompts = repo_prompts_dir();
        let repo_root = prompts.parent().unwrap();
        let ignored_env = world.home.join("nonexistent-env-prompts");
        world.start_daemon_in(repo_root, Some(Path::new("prompts")), Some(&ignored_env));

        let output = world.run_agent(&["run", "claude-1", "Do the work."], Some(&ignored_env));
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

        let committed = world.signals.join("committed");
        eventually("the fake CLI commit to finish", || committed.exists());

        assert_eq!(world.signal_text("seen-prompts-dir"), prompts.display().to_string());
        assert_ne!(
            world.signal_text("refused-status"),
            "0",
            "commit without Step trailer must be refused by guard-commit"
        );
        let refused_stderr = world.signal_text("refused-stderr");
        assert!(
            !refused_stderr.contains("was not judged"),
            "guard-commit must not fail open on relative --prompts-dir: {refused_stderr}"
        );
        assert_eq!(
            world.signal_text("accepted-status"),
            "0",
            "guarded commit with Step trailer must succeed: {}",
            world.signal_text("accepted-stderr")
        );
    }
}
