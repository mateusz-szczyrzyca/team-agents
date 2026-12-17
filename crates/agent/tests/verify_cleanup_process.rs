//! Process tests for the cleanup of verification checkouts below `AGENTS_HOME/verify/<task>/` (#953): leftovers of a
//! daemon stop are removed at the next start, a task's verify directory goes when the task ends, the census cache
//! stays, and a removal that fails leaves the daemon running with a warning.

#[cfg(test)]
#[path = "support/recorded_worktree.rs"]
mod recorded_worktree;

#[cfg(test)]
mod verify_cleanup_process {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::str::FromStr;
    use std::time::{Duration, Instant};

    use agent_core::config::{AbsolutePath, RepoName};
    use agent_core::ids::{TaskId, TeamId};
    use agent_core::log::{LogEntry, LogLevel};
    use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
    use agent_core::status::TaskStatus;
    use agent_runtime::history::Reader;
    use agent_runtime::store::Home;
    use rustix::process::{Pid, Signal};

    const PATIENCE: Duration = Duration::from_secs(60);
    const TASK: &str = "task-20261211-153001-k3x9";
    const TEAM: &str = "team-20261211-153000-t5m8";
    const LIST: &str = "Build it.\n\n1. Feature\n[ ] 1.1 Item\n    Do it.\n";

    struct RestorePermissions(PathBuf);

    impl Drop for RestorePermissions {
        fn drop(&mut self) {
            if let Err(error) = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700)) {
                eprintln!("cannot restore permissions of {}: {error}", self.0.display());
            }
        }
    }

    struct Reaped(Option<Child>);

    impl Reaped {
        fn new(child: Child) -> Self {
            Self(Some(child))
        }
    }

    impl Drop for Reaped {
        fn drop(&mut self) {
            let Some(child) = self.0.as_mut() else {
                return;
            };
            if let Ok(raw) = i32::try_from(child.id())
                && let Some(pid) = Pid::from_raw(raw)
                && let Err(error) = rustix::process::kill_process(pid, Signal::TERM)
            {
                eprintln!("daemon process not signalled on drop: {error}");
            }
            if let Err(error) = child.wait() {
                eprintln!("daemon process not waited on drop: {error}");
            }
        }
    }

    fn agent() -> Command {
        Command::new(env!("CARGO_BIN_EXE_agent"))
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().expect("utf8")).expect("abs")
    }

    fn prompts() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts")
    }

    fn raw_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .expect("spawn git");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
        String::from_utf8(out.stdout)
            .expect("utf8 git output")
            .trim()
            .to_owned()
    }

    fn make_home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = Home::new(&abs(dir.path()));
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        fs::write(
            home.config_file(),
            format!(
                "[agents.claude-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n\
                 [binaries]\nclaude = \"{fake}\"\n\
                 [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
                 [verify]\nsandbox = false\ncensus = \"off\"\n\
                 [sandbox]\nmode = \"off\"\n\
                 [limits]\nidle_team_minutes = 100000\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n"
            ),
        )
        .expect("write config");
        (dir, home)
    }

    /// Seeds a solo task of `claude-1` with a recorded worktree and returns the task's worktree path.
    fn seed(home: &Home, done: bool, scenario: &str) -> PathBuf {
        let task = TaskId::from_str(TASK).expect("task id");
        let repo = RepoName::from_str("example").expect("repo");
        let mut member = Member::new(task.clone(), Participant::Normal("claude-1".parse().expect("agent")));
        if done {
            member.transition(TaskStatus::Running).expect("running");
            member.transition(TaskStatus::Done).expect("done");
        }
        let team = Team::new(
            TeamId::from_str(TEAM).expect("team id"),
            repo.clone(),
            Timestamp::from_str("2026-12-11T19:15:00Z").expect("ts"),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).expect("list"),
            Crew::solo(member).expect("solo"),
        );
        let mut state = State::new();
        state.insert_team(team).expect("insert team");
        let worktree = home.worktree_dir(&repo, &task);
        crate::recorded_worktree::create(home, &worktree, "fixture\n");
        fs::write(worktree.join(".fake-scenario"), scenario).expect("scenario");
        fs::write(home.state_file(), state.to_json().expect("state json")).expect("write state");
        worktree
    }

    fn spawn_daemon(home: &Home) -> Reaped {
        let log = fs::File::create(home.root().join("daemon.log")).expect("daemon log");
        let child = agent()
            .arg("daemon")
            .arg("--prompts-dir")
            .arg(prompts())
            .env("AGENTS_HOME", home.root())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .expect("spawn daemon");
        let deadline = Instant::now() + PATIENCE;
        while !home.socket_file().exists() {
            assert!(Instant::now() < deadline, "daemon did not create socket");
            std::thread::sleep(Duration::from_millis(25));
        }
        Reaped::new(child)
    }

    fn logs(home: &Home) -> Vec<LogEntry> {
        Reader::open(&home.history_file())
            .map(|reader| reader.daemon_logs().expect("daemon logs"))
            .unwrap_or_default()
    }

    fn wait_logs(home: &Home, what: &str, ready: impl Fn(&[LogEntry]) -> bool) -> Vec<LogEntry> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let rows = logs(home);
            if ready(&rows) {
                return rows;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}: {rows:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_until(what: &str, ready: impl Fn() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !ready() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn task_status(home: &Home) -> TaskStatus {
        let task = TaskId::from_str(TASK).expect("task id");
        let state = State::from_json(&fs::read_to_string(home.state_file()).expect("state")).expect("parse state");
        state.find_task(&task).expect("task").member.status()
    }

    fn event_name(row: &LogEntry) -> &str {
        row.event().as_str()
    }

    fn field<'a>(row: &'a LogEntry, name: &str) -> Option<&'a serde_json::Value> {
        row.fields().get(name)
    }

    fn add_nested_worktree(worktree: &Path, verify_task: &Path, slot: &str) -> PathBuf {
        let slot_dir = verify_task.join(slot);
        fs::create_dir_all(&slot_dir).expect("slot dir");
        let checkout = slot_dir.join(TASK);
        raw_git(
            worktree,
            &["worktree", "add", "--detach", checkout.to_str().expect("utf8"), "HEAD"],
        );
        checkout
    }

    fn make_repo(dir: &Path) {
        fs::create_dir_all(dir).expect("repo dir");
        raw_git(dir, &["init", "-q", "-b", "main"]);
        fs::write(dir.join("README.md"), "foreign\n").expect("readme");
        raw_git(dir, &["add", "README.md"]);
        raw_git(
            dir,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "Foreign",
            ],
        );
    }

    #[test]
    fn leftover_verify_checkouts_are_removed_at_start() {
        let (_dir, home) = make_home();
        let worktree = seed(&home, true, "done");
        let task = TaskId::from_str(TASK).expect("task id");
        let verify_task = home.root().join("verify").join(task.as_str());
        let check = verify_task.join("check-7-0");
        fs::create_dir_all(&verify_task).expect("verify task");
        raw_git(
            &worktree,
            &["worktree", "add", "--detach", check.to_str().expect("utf8"), "HEAD"],
        );
        let plain = verify_task.join("3");
        fs::create_dir(&plain).expect("plain checkout");
        fs::write(plain.join("stale"), "stale").expect("stale file");
        let census = home.root().join("verify/census/0123456789abcdef.json");
        fs::create_dir_all(census.parent().expect("census parent")).expect("census dir");
        fs::write(&census, "{}").expect("census file");

        let _daemon = spawn_daemon(&home);

        let rows = wait_logs(&home, "two startup removals", |rows| {
            rows.iter()
                .filter(|row| event_name(row) == "verify_checkout_removed")
                .count()
                >= 2
        });
        let removed: Vec<&LogEntry> = rows
            .iter()
            .filter(|row| event_name(row) == "verify_checkout_removed")
            .collect();
        assert_eq!(removed.len(), 2, "{rows:?}");
        for row in &removed {
            assert_eq!(row.level(), LogLevel::Info, "{row:?}");
            assert_eq!(row.task(), Some(&task), "{row:?}");
            assert_eq!(field(row, "reason"), Some(&serde_json::json!("startup")), "{row:?}");
            assert!(
                field(row, "path").and_then(serde_json::Value::as_str).is_some(),
                "{row:?}"
            );
            assert!(
                field(row, "bytes").and_then(serde_json::Value::as_u64).is_some(),
                "{row:?}"
            );
        }
        wait_until("the empty task verify directory to be removed", || {
            !verify_task.exists()
        });
        assert!(!check.exists(), "the worktree checkout must be gone");
        assert!(!plain.exists(), "the plain checkout must be gone");
        assert!(!verify_task.exists(), "the empty task verify directory must be gone");
        let listed = raw_git(&worktree, &["worktree", "list", "--porcelain"]);
        assert!(
            !listed.contains("check-7-0"),
            "the worktree registration must be gone: {listed}"
        );
        assert!(census.is_file(), "the census cache must stay");
    }

    #[test]
    fn a_task_that_ends_leaves_no_verify_directory() {
        let (_dir, home) = make_home();
        let worktree = seed(&home, false, "hold");
        let task = TaskId::from_str(TASK).expect("task id");
        let verify_task = home.root().join("verify").join(task.as_str());
        let check = verify_task.join("check-1-0");
        let _daemon = spawn_daemon(&home);
        wait_until("the run to start", || worktree.join(".fake-args").is_file());
        fs::create_dir_all(&check).expect("checkout");
        fs::write(check.join("file"), "checkout bytes").expect("checkout file");

        fs::write(worktree.join(".fake-continue"), "").expect("continue");
        wait_until("the task to be done", || task_status(&home) == TaskStatus::Done);
        wait_until("the verify directory to be removed", || !verify_task.exists());

        let rows = wait_logs(&home, "the task_ended removal", |rows| {
            rows.iter().any(|row| {
                event_name(row) == "verify_checkout_removed"
                    && field(row, "reason") == Some(&serde_json::json!("task_ended"))
            })
        });
        let ended: Vec<&LogEntry> = rows
            .iter()
            .filter(|row| {
                event_name(row) == "verify_checkout_removed"
                    && field(row, "reason") == Some(&serde_json::json!("task_ended"))
            })
            .collect();
        assert_eq!(ended.len(), 1, "{rows:?}");
        assert_eq!(ended[0].level(), LogLevel::Info);
        assert_eq!(ended[0].task(), Some(&task));
        assert_eq!(
            field(ended[0], "path").and_then(serde_json::Value::as_str),
            verify_task.to_str()
        );
        assert!(field(ended[0], "bytes").and_then(serde_json::Value::as_u64).is_some());
    }

    #[test]
    fn a_failed_removal_does_not_fail_the_start() {
        let (_dir, home) = make_home();
        let _worktree = seed(&home, true, "done");
        let task = TaskId::from_str(TASK).expect("task id");
        let verify_task = home.root().join("verify").join(task.as_str());
        let check = verify_task.join("check-1-0");
        fs::create_dir_all(&check).expect("checkout");
        fs::write(check.join("file"), "checkout bytes").expect("checkout file");
        fs::set_permissions(&verify_task, fs::Permissions::from_mode(0o500)).expect("read-only parent");
        let _restore = RestorePermissions(verify_task.clone());

        let _daemon = spawn_daemon(&home);

        let rows = wait_logs(&home, "the failed removal warning", |rows| {
            rows.iter()
                .any(|row| row.level() == LogLevel::Warn && row.task() == Some(&task))
        });
        let warnings: Vec<&LogEntry> = rows
            .iter()
            .filter(|row| row.level() == LogLevel::Warn && row.task() == Some(&task))
            .collect();
        assert_eq!(warnings.len(), 1, "{rows:?}");
        assert!(
            !rows
                .iter()
                .any(|row| { event_name(row) == "verify_checkout_removed" && row.task() == Some(&task) }),
            "a failed removal must not log a removal row: {rows:?}"
        );
        assert!(check.exists(), "the checkout that could not be removed stays");
    }

    #[test]
    fn nested_leftover_worktrees_are_removed_at_start() {
        let (_dir, home) = make_home();
        let worktree = seed(&home, true, "done");
        let task = TaskId::from_str(TASK).expect("task id");
        let verify_task = home.root().join("verify").join(task.as_str());
        let check = add_nested_worktree(&worktree, &verify_task, "check-7-0");
        let gate = add_nested_worktree(&worktree, &verify_task, "3");

        let _daemon = spawn_daemon(&home);

        let rows = wait_logs(&home, "two nested startup removals", |rows| {
            rows.iter()
                .filter(|row| event_name(row) == "verify_checkout_removed")
                .count()
                >= 2
        });
        wait_until("the task verify directory to be removed", || !verify_task.exists());
        assert!(!check.exists(), "the nested check checkout must be gone");
        assert!(!gate.exists(), "the nested gate checkout must be gone");
        let listed = raw_git(&worktree, &["worktree", "list", "--porcelain"]);
        assert!(
            !listed.contains("check-7-0"),
            "the check registration must be gone: {listed}"
        );
        assert!(
            !listed.contains("/verify/"),
            "no verify registration may remain: {listed}"
        );
        let removed: Vec<&LogEntry> = rows
            .iter()
            .filter(|row| event_name(row) == "verify_checkout_removed")
            .collect();
        assert_eq!(removed.len(), 2, "{rows:?}");
        assert!(
            rows.iter()
                .all(|row| !(row.level() == LogLevel::Warn && row.task() == Some(&task))),
            "{rows:?}"
        );
    }

    #[test]
    fn nested_worktree_is_removed_with_its_registration_when_a_task_ends() {
        let (_dir, home) = make_home();
        let worktree = seed(&home, false, "hold");
        let task = TaskId::from_str(TASK).expect("task id");
        let verify_task = home.root().join("verify").join(task.as_str());
        let _daemon = spawn_daemon(&home);
        wait_until("the run to start", || worktree.join(".fake-args").is_file());
        let check = add_nested_worktree(&worktree, &verify_task, "check-1-0");

        fs::write(worktree.join(".fake-continue"), "").expect("continue");
        wait_until("the task to be done", || task_status(&home) == TaskStatus::Done);
        wait_until("the verify directory to be removed", || !verify_task.exists());

        let rows = wait_logs(&home, "the task_ended removal", |rows| {
            rows.iter().any(|row| {
                event_name(row) == "verify_checkout_removed"
                    && field(row, "reason") == Some(&serde_json::json!("task_ended"))
            })
        });
        let ended: Vec<&LogEntry> = rows
            .iter()
            .filter(|row| {
                event_name(row) == "verify_checkout_removed"
                    && field(row, "reason") == Some(&serde_json::json!("task_ended"))
            })
            .collect();
        assert_eq!(ended.len(), 1, "{rows:?}");
        assert!(!check.exists(), "the nested checkout must be gone");
        let listed = raw_git(&worktree, &["worktree", "list", "--porcelain"]);
        assert!(!listed.contains("check-1-0"), "the registration must be gone: {listed}");
    }

    #[test]
    fn a_read_only_leftover_checkout_is_removed_at_start() {
        let (_dir, home) = make_home();
        let worktree = seed(&home, true, "done");
        let task = TaskId::from_str(TASK).expect("task id");
        let verify_task = home.root().join("verify").join(task.as_str());
        let check = add_nested_worktree(&worktree, &verify_task, "check-7-0");
        let readonly = check.join("readonly");
        fs::create_dir(&readonly).expect("readonly dir");
        fs::write(readonly.join("file"), "readonly bytes").expect("readonly file");
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o500)).expect("read-only subdir");
        let _restore = RestorePermissions(readonly.clone());

        let _daemon = spawn_daemon(&home);

        let rows = wait_logs(&home, "the read-only checkout removal", |rows| {
            rows.iter().any(|row| event_name(row) == "verify_checkout_removed")
        });
        wait_until("the task verify directory to be removed", || !verify_task.exists());
        assert!(!check.exists(), "the read-only checkout must be gone");
        assert!(
            rows.iter()
                .all(|row| !(row.level() == LogLevel::Warn && row.task() == Some(&task))),
            "{rows:?}"
        );
        let listed = raw_git(&worktree, &["worktree", "list", "--porcelain"]);
        assert!(!listed.contains("check-7-0"), "the registration must be gone: {listed}");
    }

    #[test]
    fn an_unregistered_leftover_checkout_is_removed_at_start() {
        let (_dir, home) = make_home();
        let _worktree = seed(&home, true, "done");
        let task = TaskId::from_str(TASK).expect("task id");
        let verify_task = home.root().join("verify").join(task.as_str());
        let slot = verify_task.join("check-9-0");
        let checkout = slot.join(task.as_str());
        fs::create_dir_all(&checkout).expect("checkout");
        fs::write(checkout.join(".git"), "gitdir: /nonexistent/worktree\n").expect("git file");
        fs::write(checkout.join("file"), "leftover").expect("file");

        let _daemon = spawn_daemon(&home);

        let rows = wait_logs(&home, "the unregistered checkout removal", |rows| {
            rows.iter().any(|row| event_name(row) == "verify_checkout_removed")
        });
        wait_until("the task verify directory to be removed", || !verify_task.exists());
        assert!(!slot.exists(), "the slot must be gone");
        assert!(
            rows.iter()
                .all(|row| !(row.level() == LogLevel::Warn && row.task() == Some(&task))),
            "{rows:?}"
        );
    }

    #[test]
    fn unknown_verify_directories_are_removed_from_disk_only_and_check_build_stays() {
        let (_dir, home) = make_home();
        let worktree = seed(&home, true, "done");
        let task = TaskId::from_str(TASK).expect("task id");
        fs::remove_dir_all(&worktree).expect("remove task worktree");
        let unknown_task = home.root().join("verify/not-a-task/check-7-0");
        fs::create_dir_all(&unknown_task).expect("unknown task checkout");
        fs::write(unknown_task.join("file"), "unknown").expect("file");
        let verify_task = home.root().join("verify").join(task.as_str());
        let unknown_repo = verify_task.join("check-7-0").join(task.as_str());
        fs::create_dir_all(&unknown_repo).expect("unknown repo checkout");
        fs::write(unknown_repo.join("file"), "bytes").expect("file");
        let check_build = home.root().join("verify/check-build");
        fs::create_dir_all(&check_build).expect("check-build");

        let _daemon = spawn_daemon(&home);

        let rows = wait_logs(&home, "two disk-only removals", |rows| {
            rows.iter()
                .filter(|row| event_name(row) == "verify_checkout_removed")
                .count()
                >= 2
        });
        wait_until("the unknown task directory to be removed", || {
            !home.root().join("verify/not-a-task").exists()
        });
        wait_until("the unknown repo task directory to be removed", || {
            !verify_task.exists()
        });
        assert!(check_build.is_dir(), "check-build must not be swept");
        let removed: Vec<&LogEntry> = rows
            .iter()
            .filter(|row| event_name(row) == "verify_checkout_removed")
            .collect();
        assert_eq!(removed.len(), 2, "{rows:?}");
        assert!(
            rows.iter()
                .all(|row| row.level() != LogLevel::Warn || row.task().is_none()),
            "{rows:?}"
        );
    }

    #[test]
    fn a_leftover_checkout_is_removed_through_the_saved_checkout() {
        let (_dir, home) = make_home();
        let worktree = seed(&home, true, "done");
        let task = TaskId::from_str(TASK).expect("task id");
        let repo = RepoName::from_str("example").expect("repo");
        let verify_task = home.root().join("verify").join(task.as_str());
        let check = add_nested_worktree(&worktree, &verify_task, "check-7-0");
        let source = home.root().join("fixture-repositories").join(task.as_str());
        assert!(source.join(".git").exists(), "the source repository exists");
        fs::remove_dir_all(&worktree).expect("remove task worktree");
        let file = home.snapshot_checkout_file(&repo);
        fs::create_dir_all(file.parent().expect("parent")).expect("snapshot dir");
        fs::write(&file, format!("{}\n", source.display())).expect("saved checkout");

        let _daemon = spawn_daemon(&home);

        let rows = wait_logs(&home, "the saved-checkout removal", |rows| {
            rows.iter().any(|row| event_name(row) == "verify_checkout_removed")
        });
        wait_until("the task verify directory to be removed", || !verify_task.exists());
        assert!(!check.exists(), "the checkout must be gone");
        let listed = raw_git(&source, &["worktree", "list", "--porcelain"]);
        assert!(
            !listed.contains("check-7-0"),
            "the registration must be removed through the saved checkout: {listed}"
        );
        assert!(
            rows.iter()
                .all(|row| !(row.level() == LogLevel::Warn && row.task() == Some(&task))),
            "{rows:?}"
        );
    }

    #[test]
    fn a_leftover_checkout_is_removed_through_a_sibling_worktree() {
        let (_dir, home) = make_home();
        let worktree = seed(&home, true, "done");
        let task = TaskId::from_str(TASK).expect("task id");
        let repo = RepoName::from_str("example").expect("repo");
        let verify_task = home.root().join("verify").join(task.as_str());
        let check = add_nested_worktree(&worktree, &verify_task, "check-7-0");
        let sibling_task = TaskId::from_str("task-20261211-153002-k3x9").expect("sibling task");
        let sibling = home.worktree_dir(&repo, &sibling_task);
        fs::create_dir_all(sibling.parent().expect("sibling parent")).expect("parent");
        raw_git(
            &worktree,
            &["worktree", "add", "--detach", sibling.to_str().expect("utf8"), "HEAD"],
        );
        agent_runtime::git::identity::capture(&home, &sibling).expect("capture sibling identity");
        fs::remove_dir_all(&worktree).expect("remove task worktree");

        let _daemon = spawn_daemon(&home);

        let rows = wait_logs(&home, "the sibling-worktree removal", |rows| {
            rows.iter().any(|row| event_name(row) == "verify_checkout_removed")
        });
        wait_until("the task verify directory to be removed", || !verify_task.exists());
        assert!(!check.exists(), "the checkout must be gone");
        assert!(sibling.join(".git").exists(), "the sibling worktree must stay");
        let listed = raw_git(&sibling, &["worktree", "list", "--porcelain"]);
        assert!(
            !listed.contains("check-7-0"),
            "the registration must be removed through the sibling worktree: {listed}"
        );
        assert!(
            rows.iter()
                .all(|row| !(row.level() == LogLevel::Warn && row.task() == Some(&task))),
            "{rows:?}"
        );
    }

    #[test]
    fn redirected_task_git_does_not_remove_a_foreign_worktree() {
        let (dir, home) = make_home();
        let worktree = seed(&home, true, "done");
        let task = TaskId::from_str(TASK).expect("task id");
        let verify_task = home.root().join("verify").join(task.as_str());
        let foreign = dir.path().join("foreign-repository");
        make_repo(&foreign);
        let slot = verify_task.join("check-7-0");
        fs::create_dir_all(&slot).expect("slot dir");
        let foreign_checkout = slot.join(task.as_str());
        raw_git(
            &foreign,
            &[
                "worktree",
                "add",
                "--detach",
                foreign_checkout.to_str().expect("utf8"),
                "HEAD",
            ],
        );
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", foreign.join(".git").display()),
        )
        .expect("redirect task git");

        let _daemon = spawn_daemon(&home);

        let rows = wait_logs(&home, "the refused cleanup warning", |rows| {
            rows.iter()
                .any(|row| row.level() == LogLevel::Warn && row.task() == Some(&task))
        });
        let listed = raw_git(&foreign, &["worktree", "list", "--porcelain"]);
        assert!(
            listed.contains("check-7-0"),
            "the foreign registration must stay: {listed}"
        );
        assert!(foreign_checkout.join(".git").exists(), "the foreign checkout must stay");
        assert!(
            rows.iter()
                .all(|row| !(event_name(row) == "verify_checkout_removed" && row.task() == Some(&task))),
            "{rows:?}"
        );
    }
}
