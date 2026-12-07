//! Task-file worker blocks are checked by the real CLI before a team starts.

#[cfg(test)]
mod worker_steps_process {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::time::{Duration, Instant};

    /// Errors in the isolated process fixture retain their original causes.
    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    /// A temporary repository and home, with no connection to the installed daemon.
    struct World {
        /// Owns all fixture files until the daemon has stopped.
        root: tempfile::TempDir,
        /// The isolated daemon's home.
        home: PathBuf,
        /// The checkout from which the CLI runs.
        repo: PathBuf,
    }

    fn git(repo: &Path, args: &[&str]) -> Result<()> {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()?;
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8(output.stderr)?
        );
        Ok(())
    }

    impl World {
        fn new() -> Result<Self> {
            let root = tempfile::tempdir()?;
            let home = root.path().join("home");
            let repo = root.path().join("example");
            std::fs::create_dir(&home)?;
            std::fs::create_dir(&repo)?;
            git(&repo, &["init", "-q", "-b", "main"])?;
            let origin = root.path().join("example.git");
            std::fs::create_dir(&origin)?;
            git(&origin, &["init", "-q", "--bare", "-b", "main"])?;
            git(
                &repo,
                &[
                    "remote",
                    "add",
                    "origin",
                    origin.to_str().ok_or("non-UTF-8 fixture path")?,
                ],
            )?;
            std::fs::write(repo.join("README.md"), "Fixture.\n")?;
            git(&repo, &["add", "README.md"])?;
            git(&repo, &["commit", "-q", "-m", "Start"])?;
            git(&repo, &["push", "-q", "origin", "main"])?;
            Ok(Self { root, home, repo })
        }

        fn run(&self, check: &str) -> Result<Output> {
            let list = self.root.path().join("tasks.md");
            std::fs::write(
                &list,
                format!(
                    "Brief.\n\n1. Feature\n[ ] 1.1 Item\n    Worker steps:\n    - W1 Add rows\n      Files: docs/log.md\n      Check: {check}\n"
                ),
            )?;
            Ok(Command::new(env!("CARGO_BIN_EXE_agent"))
                .args(["run", "claude-1", "--file"])
                .arg(list)
                .current_dir(&self.repo)
                .env("AGENTS_HOME", &self.home)
                .output()?)
        }

        fn start(&self) -> Result<Child> {
            let source = Path::new(env!("CARGO_MANIFEST_DIR"));
            let bus = if let Some(binary) = std::env::var_os("AGENTBUS_UNDER_TEST") {
                PathBuf::from(binary)
            } else {
                let binary = self.root.path().join("agentbus");
                let output = Command::new("go")
                    .args(["build", "-o"])
                    .arg(&binary)
                    .arg(".")
                    .current_dir(source.join("../../agentbus"))
                    .output()?;
                assert!(output.status.success(), "{}", String::from_utf8(output.stderr)?);
                binary
            };
            std::fs::write(
                self.home.join("agents.toml"),
                format!(
                    "[agents.claude-1]\ncli = \"claude\"\nargs = [\"--scenario\", \"sleep\", \"--as\", \"claude-1\"]\n\
                 [investigators.inv-r1]\ncli = \"claude\"\n[investigators.inv-r2]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\nagentbus = \"{}\"\n\
                 [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n[disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                    source.join("tests/fixtures/team-cli.sh").display(),
                    bus.display()
                ),
            )?;
            Ok(Command::new(env!("CARGO_BIN_EXE_agent"))
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(source.join("../../prompts"))
                .env("AGENTS_HOME", &self.home)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?)
        }
    }

    #[test]
    fn bad_worker_block_exits_nonzero_and_names_the_physical_line() -> Result<()> {
        let world = World::new()?;
        let output = world.run("reviewer")?;
        assert_eq!(output.status.code(), Some(1));
        let error = String::from_utf8(output.stderr)?;
        assert!(
            error.contains("line 8: worker step Check: must not be reviewer"),
            "{error}"
        );
        assert!(!world.home.join("state.json").exists());
        Ok(())
    }

    #[test]
    fn good_worker_block_starts_a_team() -> Result<()> {
        let world = World::new()?;
        let mut daemon = world.start()?;
        // Always reap the isolated daemon, including when a fixture assertion panics.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
            let deadline = Instant::now()
                .checked_add(Duration::from_secs(30))
                .ok_or("deadline overflow")?;
            while !world.home.join("agent.sock").exists() {
                assert!(Instant::now() < deadline, "daemon did not create its socket");
                assert_eq!(daemon.try_wait()?, None, "daemon exited before listening");
                std::thread::sleep(Duration::from_millis(10));
            }
            let output = world.run("grep -q worker_step_given docs/log.md")?;
            assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8(output.stderr)?);
            let state: agent_core::state::State =
                serde_json::from_slice(&std::fs::read(world.home.join("state.json"))?)?;
            assert_eq!(state.teams().len(), 1);
            Ok(())
        }));
        let pid = rustix::process::Pid::from_raw(i32::try_from(daemon.id())?).ok_or("invalid daemon pid")?;
        rustix::process::kill_process(pid, rustix::process::Signal::TERM)?;
        let status = daemon.wait()?;
        assert!(status.success(), "daemon shutdown: {status}");
        match outcome {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
    #[test]
    fn bad_worker_block_reports_its_problem_only_once() -> Result<()> {
        let world = World::new()?;
        let output = world.run("reviewer")?;
        assert_eq!(output.status.code(), Some(1));
        let error = String::from_utf8(output.stderr)?;
        assert_eq!(
            error.matches("worker step Check: must not be reviewer").count(),
            1,
            "{error}"
        );
        Ok(())
    }
}
