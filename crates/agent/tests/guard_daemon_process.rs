//! The commit guard of a sandboxed run: it asks the daemon through the control socket, which the run can reach, while
//! the bus itself stays closed to it.

#[cfg(test)]
#[path = "support/recorded_worktree.rs"]
mod recorded_worktree;

#[cfg(test)]
mod guard_daemon_process {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::str::FromStr;
    use std::time::{Duration, Instant};

    use agent_core::config::{AbsolutePath, RepoName};
    use agent_core::ids::{TaskId, TeamId};
    use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
    use agent_runtime::store::Home;
    use rustix::process::{Pid, Signal};

    /// The longest any wait of these tests lasts.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// The task the run belongs to and whose worktree the commit is made in.
    const TASK: &str = "task-20261111-153001-k3x9";

    /// The team the task belongs to.
    const TEAM: &str = "team-20261111-153000-t5m8";

    /// The task list of the seeded team.
    const LIST: &str = "Guard it.\n\n1. Work\n[ ] 1.1 Item\n    Do it.\n";

    /// A daemon process that is killed and waited for when the guard is dropped.
    struct Daemon(Option<Child>);

    impl Drop for Daemon {
        fn drop(&mut self) {
            if let Some(child) = self.0.as_mut() {
                // The process may have ended already; the test checks what matters, the socket and the exit.
                let _ignored_when_already_gone = child.kill();
                let _ignored_when_already_waited = child.wait();
            }
        }
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn prompts() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts")
    }

    /// A home whose configuration names the fake `claude` and the bus at `bus`.
    fn home_with_bus(bus: &Path) -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(dir.path()));
        write_config(&home, bus);
        (dir, home)
    }

    /// Writes the home's configuration naming the fake `claude` and the bus at `bus`; a call over an existing home
    /// replaces the bus.
    fn write_config(home: &Home, bus: &Path) {
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::write(
            home.config_file(),
            format!(
                "[agents.claude-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n\
                 [binaries]\nclaude = \"{fake}\"\nagentbus = \"{}\"\n\
                 [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                bus.display()
            ),
        )
        .unwrap();
    }

    /// An executable `agentbus` that refuses everything for a process of a run (`AGENT_RUN_TASK` set), and answers
    /// `helper-dump` like the bus outside a run: the run cannot open the bus, but the daemon can.
    fn sandboxed_bus(home: &Home) -> PathBuf {
        let bus = home.root().join("guard-agentbus");
        std::fs::write(
            &bus,
            "#!/bin/sh\n[ -n \"$AGENT_RUN_TASK\" ] && exit 23\ncat <<'BUS'\n\
             [{\"id\":42,\"step\":\"1.1\",\"status\":\"running\"}]\nBUS\n",
        )
        .unwrap();
        std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
        bus
    }

    fn start_daemon(home: &Home) -> Daemon {
        Daemon(Some(
            Command::new(env!("CARGO_BIN_EXE_agent"))
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(prompts())
                .env("AGENTS_HOME", home.root())
                // The daemon has no run's variables; the process running these tests may have them.
                .env_remove("AGENT_RUN_HOME")
                .env_remove("AGENT_RUN_TASK")
                .env_remove("AGENT_RUN_TOKEN")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        ))
    }

    /// Calls `check` until it returns true, for at most [`PATIENCE`].
    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Stops the daemon with SIGTERM and waits for it to end.
    fn stop(mut daemon: Daemon) -> Output {
        let child = daemon.0.take().unwrap();
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        rustix::process::kill_process(pid, Signal::TERM).unwrap();
        child.wait_with_output().unwrap()
    }

    /// A state with one solo team of the task, the worktree of that task on the fixture branch, and the plan and the
    /// worker-step record of the holder: step 1.1 is with a worker, whose request is H42.
    fn seeded(home: &Home) -> PathBuf {
        let task = TaskId::from_str(TASK).unwrap();
        let repo = RepoName::from_str("team-agents").unwrap();
        // The home's prompts directory, absolute so the link's own directory cannot move it.
        std::os::unix::fs::symlink(
            std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")))
                .unwrap()
                .join("../../prompts"),
            home.root().join("prompts"),
        )
        .unwrap();
        let member = Member::new(task.clone(), Participant::Normal("claude-1".parse().unwrap()));
        let team = Team::new(
            TeamId::from_str(TEAM).unwrap(),
            repo.clone(),
            Timestamp::from_str("2026-11-11T19:15:00Z").unwrap(),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            Crew::solo(member).unwrap(),
        );
        let mut state = State::new();
        state.insert_team(team).unwrap();
        std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
        let worktree = home.worktree_dir(&repo, &task);
        crate::recorded_worktree::create_on_branch(
            home,
            &worktree,
            crate::recorded_worktree::FIXTURE_WORK_BRANCH,
            None,
            "fixture\n",
        );
        std::fs::write(worktree.join(".fake-scenario"), "token-hold").unwrap();
        std::fs::create_dir_all(worktree.join(".agent")).unwrap();
        std::fs::write(
            worktree.join(".agent/plan.md"),
            "Guard it.\n\n1. Work\n[ ] 1.1 Change file\n    For: R1\n    Files: first.txt\n",
        )
        .unwrap();
        std::fs::create_dir_all(home.task_dir(&task)).unwrap();
        std::fs::write(
            home.task_dir(&task).join("worker-steps.json"),
            r#"{"steps":{"1.1":{"state":"out","request":42,"given":"2026-11-11T19:15:00Z"}}}"#,
        )
        .unwrap();
        let head = git(["rev-parse", "HEAD"], &worktree);
        std::fs::write(worktree.join("first.txt"), "holder\n").unwrap();
        git(["add", "first.txt"], &worktree);
        std::fs::write(worktree.join(".head-before-commit"), head).unwrap();
        worktree
    }

    /// Runs git in `directory` and unwraps its success.
    fn git(args: [&str; 2], directory: &Path) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(directory)
            .env("GIT_CONFIG_COUNT", "0")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// The run token of the one live run, once its file is written.
    fn run_token_of(home: &Home) -> String {
        let tokens = home.root().join("run-tokens");
        eventually("the run token file", || {
            std::fs::read_dir(&tokens).is_ok_and(|mut search| {
                search.any(|entry| entry.unwrap().path().extension().is_some_and(|ext| ext == "token"))
            })
        });
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&tokens).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "token") {
                found.push(std::fs::read_to_string(&path).unwrap());
            }
        }
        assert_eq!(found.len(), 1, "one run holds one token: {found:?}");
        found.remove(0)
    }

    /// The directory of the one run the daemon has started for the task.
    fn run_dir_of(home: &Home) -> PathBuf {
        let task = TaskId::from_str(TASK).unwrap();
        eventually("the run directory", || {
            std::fs::read_dir(home.runs_dir(&task)).is_ok_and(|mut entries| entries.next().is_some())
        });
        let mut entries = std::fs::read_dir(home.runs_dir(&task)).unwrap();
        let run = entries.next().unwrap().unwrap().path();
        assert!(entries.next().is_none(), "one run is going");
        run
    }

    /// Commits the staged change with the hook of `home` and the credentials of the run.
    fn hook_commit(home: &Home, worktree: &Path, token: &str, run_dir: &Path) -> Output {
        let hooks = home.root().join("commit-hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let hook = hooks.join("commit-msg");
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\nAGENTS_HOME='{}' exec '{}' guard-commit --run-dir '{}' \"$1\"\n",
                home.root().display(),
                env!("CARGO_BIN_EXE_agent"),
                run_dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        Command::new("git")
            .arg("-c")
            .arg(format!("core.hooksPath={}", hooks.display()))
            .args([
                "-c",
                "user.name=Holder",
                "-c",
                "user.email=holder@example.com",
                "commit",
                "-m",
                "Change file\n\nStep: 1.1",
            ])
            .current_dir(worktree)
            .env("AGENT_RUN_HOME", home.root())
            .env("AGENT_RUN_TASK", TASK)
            .env("AGENT_RUN_TOKEN", token)
            // The staging of the process running the tests may name its own prompts; the hook reads the home's.
            .env_remove("AGENTS_PROMPTS_DIR")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
    }

    /// The streams of `output` in one text.
    fn told(output: &Output) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    #[test]
    fn a_sandboxed_commit_over_a_workers_files_is_refused() {
        let (_dir, home) = home_with_bus(Path::new("/unused/bus"));
        let bus = sandboxed_bus(&home);
        write_config(&home, &bus);
        let seeded = seeded(&home);
        let daemon = start_daemon(&home);
        let token = run_token_of(&home);
        let run_dir = run_dir_of(&home);

        let output = hook_commit(&home, &seeded, &token, &run_dir);

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        assert_eq!(
            output.status.code(),
            Some(1),
            "the commit is refused through the daemon: {}",
            told(&output)
        );
        assert!(
            told(&output).contains("Step 1.1 is with a worker (request H42): first.txt is its file."),
            "{}",
            told(&output)
        );
        let before = std::fs::read_to_string(seeded.join(".head-before-commit")).unwrap();
        let head = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&seeded)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&head.stdout).trim(),
            before,
            "the commit stayed away"
        );
    }
}
