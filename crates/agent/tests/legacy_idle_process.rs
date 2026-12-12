//! Upgrade regressions: housekeeping reads record-less linked worktrees through the saved checkout.

#[cfg(test)]
mod legacy_idle {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use agent_core::config::{AbsolutePath, RepoName};
    use agent_core::ids::{TaskId, TeamId};
    use agent_core::log::LogEvent;
    use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
    use agent_core::status::TaskStatus;
    use agent_runtime::git::identity::record_path;
    use agent_runtime::history::Reader;
    use agent_runtime::store::Home;
    use notify::Watcher;
    use rustix::process::{Pid, Signal};

    /// Includes the minimum one-minute idle period and a bounded scheduling allowance.
    const PATIENCE: Duration = Duration::from_secs(100);
    /// A valid task key, also the admin directory selected by `git worktree add`.
    const TASK: &str = "task-20261211-153001-k3x9";
    /// Team containing one finished member and no queued work.
    const TEAM: &str = "team-20261211-153000-t5m8";

    /// Isolated installation with a real legacy worktree and one owned daemon process.
    struct LegacyHome {
        /// Owns every path used by the test.
        root: tempfile::TempDir,
        /// Temporary installation paths.
        home: Home,
        /// Repository checkout trusted by the daemon.
        checkout: PathBuf,
        /// Record-less linked worktree.
        worktree: PathBuf,
        /// Daemon joined during cleanup, including assertion failures.
        daemon: Option<Child>,
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    impl LegacyHome {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let home_path = root.path().join("home");
            fs::create_dir(&home_path).unwrap();
            let home = Home::new(&home_path.to_str().unwrap().parse::<AbsolutePath>().unwrap());
            fs::write(home.config_file(), "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nagentbus = \"/usr/bin/true\"\n[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n[limits]\nidle_team_minutes = 1\nidle_team_restarts = 0\n[disk]\nlow_free_gb = 0\nmin_free_gb = 0\n").unwrap();
            agent_core::config::Config::from_toml_str(&fs::read_to_string(home.config_file()).unwrap()).unwrap();
            let task: TaskId = TASK.parse().unwrap();
            let repo: RepoName = "example".parse().unwrap();
            let mut member = Member::new(task.clone(), Participant::Normal("claude-1".parse().unwrap()));
            member.transition(TaskStatus::Running).unwrap();
            member.transition(TaskStatus::Done).unwrap();
            let team = Team::new(
                TEAM.parse().unwrap(),
                repo.clone(),
                "2026-01-01T00:00:00Z".parse::<Timestamp>().unwrap(),
                MergeMode::Autopilot,
                TaskListText::new("Keep the finished work.\n".to_owned()).unwrap(),
                Crew::solo(member).unwrap(),
            );
            let mut state = State::new();
            state.insert_team(team).unwrap();
            fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
            let checkout = root.path().join("checkout");
            fs::create_dir(&checkout).unwrap();
            git(&checkout, &["init", "-q", "-b", "main"]);
            fs::write(checkout.join("README.md"), "base\n").unwrap();
            git(&checkout, &["add", "README.md"]);
            git(&checkout, &["commit", "-q", "-m", "Base"]);
            let worktree = home.worktree_dir(&repo, &task);
            fs::create_dir_all(worktree.parent().unwrap()).unwrap();
            git(
                &checkout,
                &["worktree", "add", "-q", "--detach", worktree.to_str().unwrap(), "main"],
            );
            let file = home.snapshot_checkout_file(&repo);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, checkout.to_str().unwrap()).unwrap();
            assert!(!record_path(&home, &worktree).unwrap().exists());
            Self {
                root,
                home,
                checkout,
                worktree,
                daemon: None,
            }
        }

        fn start(&mut self) {
            let log = fs::File::create(self.root.path().join("daemon.log")).unwrap();
            self.daemon = Some(
                Command::new(env!("CARGO_BIN_EXE_agent"))
                    .arg("daemon")
                    .arg("--prompts-dir")
                    .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"))
                    .env("AGENTS_HOME", self.home.root())
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(log)
                    .spawn()
                    .unwrap(),
            );
        }

        /// Waits on filesystem events and checks durable state, without a wall-clock sleep.
        fn wait_state(&self, ready: impl Fn(&State) -> bool) -> State {
            let (send, receive) = mpsc::channel();
            let mut watcher = notify::recommended_watcher(move |event| {
                if let Err(error) = send.send(event) {
                    eprintln!("state watcher receiver closed: {error}");
                }
            })
            .unwrap();
            watcher
                .watch(self.home.root(), notify::RecursiveMode::Recursive)
                .unwrap();
            let deadline = Instant::now() + PATIENCE;
            loop {
                let state = State::from_json(&fs::read_to_string(self.home.state_file()).unwrap()).unwrap();
                assert!(
                    state.teams().iter().all(|team| team
                        .crew()
                        .roster()
                        .iter()
                        .all(|(_, member)| member.status() != TaskStatus::Failed)),
                    "housekeeping failed a finished task"
                );
                if ready(&state) {
                    return state;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "state wait timed out: {}",
                    fs::read_to_string(self.root.path().join("daemon.log")).unwrap()
                );
                match receive.recv_timeout(remaining) {
                    Ok(event) => {
                        event.unwrap();
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(error) => panic!("state watcher disconnected: {error}"),
                }
            }
        }

        fn assert_never_failed(&mut self) {
            self.stop();
            let logs = Reader::open(&self.home.history_file()).unwrap().daemon_logs().unwrap();
            assert!(
                logs.iter().all(|entry| entry.event() != LogEvent::TaskStatusChanged
                    || entry.fields().get("to") != Some(&serde_json::json!("failed"))),
                "{logs:?}"
            );
            assert!(!record_path(&self.home, &self.worktree).unwrap().exists());
        }
    }

    impl LegacyHome {
        fn stop(&mut self) {
            if let Some(mut child) = self.daemon.take() {
                match i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
                    Some(pid) => {
                        if let Err(error) = rustix::process::kill_process(pid, Signal::TERM) {
                            eprintln!("cannot signal test daemon: {error}");
                        }
                    }
                    None => eprintln!("test daemon has no representable pid"),
                }
                if let Err(error) = child.wait() {
                    eprintln!("cannot join test daemon: {error}");
                }
            }
        }
    }

    impl Drop for LegacyHome {
        fn drop(&mut self) {
            self.stop();
        }
    }

    #[test]
    fn legacy_idle_removes_finished_team_without_failing_task() {
        let mut world = LegacyHome::new();
        fs::write(world.worktree.join("untracked.txt"), "not tracked\n").unwrap();
        world.start();
        world.wait_state(|state| state.teams().is_empty() && !world.worktree.exists());
        assert!(!world.worktree.exists());
        world.assert_never_failed();
        assert_eq!(
            git(&world.checkout, &["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
    }

    #[test]
    fn legacy_idle_bundles_detached_commit_absent_from_base() {
        let mut world = LegacyHome::new();
        fs::write(world.worktree.join("README.md"), "unmerged\n").unwrap();
        git(&world.worktree, &["commit", "-qam", "Unmerged work"]);
        let head = git(&world.worktree, &["rev-parse", "HEAD"]);
        world.start();
        world.wait_state(|state| state.teams().is_empty() && !world.worktree.exists());
        assert!(!world.worktree.exists());
        let bundle = world.home.removed_bundle(&TEAM.parse::<TeamId>().unwrap());
        let heads = git(&world.checkout, &["bundle", "list-heads", bundle.to_str().unwrap()]);
        assert_eq!(heads, format!("{head} refs/agent-removed/{TASK}"));
        world.assert_never_failed();
    }

    #[test]
    fn legacy_idle_reports_tracked_dirt_like_a_recorded_worktree() {
        let mut world = LegacyHome::new();
        fs::write(world.worktree.join("README.md"), "uncommitted work\n").unwrap();
        world.start();
        world.wait_state(|state| state.teams().first().is_some_and(|team| team.idle_watch().is_some()));
        let output = Command::new(env!("CARGO_BIN_EXE_agent"))
            .args(["remove", TEAM])
            .env("AGENTS_HOME", world.home.root())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let printed = String::from_utf8(output.stdout).unwrap();
        assert!(
            printed.contains(&format!("uncommitted tracked changes in {}", world.worktree.display())),
            "{printed}"
        );
        world.wait_state(|state| state.teams().is_empty());
        assert!(!world.worktree.exists());
        world.assert_never_failed();
    }

    #[test]
    fn legacy_idle_missing_checkout_refuses_without_failing_task() {
        let mut world = LegacyHome::new();
        let file = world.home.snapshot_checkout_file(&"example".parse().unwrap());
        fs::remove_file(&file).unwrap();
        world.start();
        let state = world.wait_state(|state| {
            state
                .teams()
                .first()
                .and_then(|team| team.idle_watch())
                .is_some_and(|watch| watch.refusal.is_some())
        });
        let team = state.team(&TEAM.parse().unwrap()).unwrap();
        assert!(
            team.idle_watch()
                .unwrap()
                .refusal
                .as_ref()
                .unwrap()
                .contains(file.to_str().unwrap())
        );
        assert_eq!(
            state.find_task(&TASK.parse().unwrap()).unwrap().member.status(),
            TaskStatus::Done
        );
        assert!(world.worktree.exists());
        world.assert_never_failed();
    }
    #[test]
    fn legacy_idle_removal_reaches_checkout_through_another_legacy_worktree() {
        let mut world = LegacyHome::new();
        let other = world.home.worktree_dir(
            &"example".parse().unwrap(),
            &"task-20261211-153002-p8v6".parse().unwrap(),
        );
        git(
            &world.checkout,
            &["worktree", "add", "-q", "--detach", other.to_str().unwrap(), "main"],
        );
        git(
            &world.checkout,
            &["worktree", "remove", world.worktree.to_str().unwrap()],
        );
        world.start();
        world.wait_state(|state| state.teams().first().is_some_and(|team| team.idle_watch().is_some()));
        let output = Command::new(env!("CARGO_BIN_EXE_agent"))
            .args(["remove", TEAM])
            .env("AGENTS_HOME", world.home.root())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        world.wait_state(|state| state.teams().is_empty());
        assert!(other.exists());
        assert!(!record_path(&world.home, &other).unwrap().exists());
        world.assert_never_failed();
    }

    #[test]
    fn legacy_idle_refuses_optional_worktree_configuration() {
        let mut world = LegacyHome::new();
        let config = world.checkout.join(".git/worktrees").join(TASK).join("config.worktree");
        fs::write(&config, "[core]\nfsmonitor = false\n").unwrap();
        world.start();
        let state = world.wait_state(|state| state.teams().first().is_some_and(|team| team.idle_watch().is_some()));
        let refusal = state.teams().first().unwrap().idle_watch().unwrap().refusal.as_ref();
        assert!(
            refusal.is_some_and(|text| text.contains(config.to_str().unwrap())),
            "{refusal:?}"
        );
        assert!(world.worktree.exists());
        world.assert_never_failed();
    }

    #[test]
    fn legacy_idle_refuses_identity_record_inspection_errors() {
        let mut world = LegacyHome::new();
        let record = record_path(&world.home, &world.worktree).unwrap();
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&record, &record).unwrap();
        world.start();
        let state = world.wait_state(|state| state.teams().first().is_some_and(|team| team.idle_watch().is_some()));
        let refusal = state.teams().first().unwrap().idle_watch().unwrap().refusal.as_ref();
        assert!(
            refusal.is_some_and(|text| text.contains(record.to_str().unwrap())),
            "{refusal:?}"
        );
        assert!(world.worktree.exists());
        world.assert_never_failed();
    }

    #[test]
    fn legacy_idle_explicit_remove_refuses_missing_or_invalid_saved_checkout() {
        for (contents, expected) in [
            (None, "cannot read saved checkout"),
            (Some("relative/path"), "invalid saved checkout"),
        ] {
            for keep_worktree in [true, false] {
                let mut world = LegacyHome::new();
                if !keep_worktree {
                    let other = world.home.worktree_dir(
                        &"example".parse().unwrap(),
                        &"task-20261211-153002-p8v6".parse().unwrap(),
                    );
                    git(
                        &world.checkout,
                        &["worktree", "add", "-q", "--detach", other.to_str().unwrap(), "main"],
                    );
                    git(
                        &world.checkout,
                        &["worktree", "remove", world.worktree.to_str().unwrap()],
                    );
                }
                let file = world.home.snapshot_checkout_file(&"example".parse().unwrap());
                match contents {
                    Some(text) => fs::write(&file, text).unwrap(),
                    None => fs::remove_file(&file).unwrap(),
                }
                world.start();
                world.wait_state(|state| state.teams().first().is_some_and(|team| team.idle_watch().is_some()));
                let output = Command::new(env!("CARGO_BIN_EXE_agent"))
                    .args(["remove", TEAM])
                    .env("AGENTS_HOME", world.home.root())
                    .output()
                    .unwrap();
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                let error = String::from_utf8(output.stderr).unwrap();
                assert!(error.contains(expected), "{error}");
                assert!(error.contains(file.to_str().unwrap()), "{error}");
                let state = State::from_json(&fs::read_to_string(world.home.state_file()).unwrap()).unwrap();
                assert_eq!(
                    state.find_task(&TASK.parse().unwrap()).unwrap().member.status(),
                    TaskStatus::Done
                );
                world.assert_never_failed();
            }
        }
    }

    #[test]
    fn legacy_idle_refuses_filesystem_monitor_execution() {
        use std::os::unix::fs::PermissionsExt;

        let mut world = LegacyHome::new();
        let marker = world.root.path().join("monitor-called");
        let monitor = world.root.path().join("monitor");
        fs::write(
            &monitor,
            format!("#!/bin/sh\nprintf called > '{}'\nexit 1\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&monitor, fs::Permissions::from_mode(0o700)).unwrap();
        git(
            &world.checkout,
            &["config", "core.fsmonitor", monitor.to_str().unwrap()],
        );
        world.start();
        world.wait_state(|state| state.teams().first().is_some_and(|team| team.idle_watch().is_some()));
        let output = Command::new(env!("CARGO_BIN_EXE_agent"))
            .args(["remove", TEAM])
            .env("AGENTS_HOME", world.home.root())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(
            !marker.exists(),
            "housekeeping invoked the configured filesystem monitor"
        );
        world.assert_never_failed();
    }
}
