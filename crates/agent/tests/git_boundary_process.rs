//! Process tests for the daemon's bound Git boundary (item 2.1, spec items 1-4).
//!
//! Each test runs `agent daemon` in a temporary `AGENTS_HOME` with a real recorded linked worktree and a planted
//! repository whose `core.fsmonitor` script would create a marker file if the daemon ever followed tampered metadata.

#[cfg(test)]
#[path = "support/recorded_worktree.rs"]
mod recorded_worktree;

#[cfg(test)]
mod git_boundary_process {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::str::FromStr;
    use std::time::{Duration, Instant};

    use agent_core::config::{AbsolutePath, RepoName};
    use agent_core::ids::{TaskId, TeamId};
    use agent_core::log::LogEvent;
    use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
    use agent_core::status::TaskStatus;
    use agent_runtime::git::identity::record_path;
    use agent_runtime::history::Reader;
    use agent_runtime::store::Home;
    use rustix::process::{Pid, Signal};

    const PATIENCE: Duration = Duration::from_secs(30);
    const TASK: &str = "task-20261211-153001-k3x9";
    const LIST: &str = "Build it.\n\n1. Feature\n[ ] 1.1 Item\n    Do it.\n";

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

    fn raw_git(dir: &Path, args: &[&str]) {
        let out = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
    }

    fn make_planted(root: &Path) -> (PathBuf, PathBuf) {
        let planted = root.join("planted.git");
        fs::create_dir_all(&planted).expect("planted dir");
        raw_git(&planted, &["init", "-q", "--bare"]);
        let marker = root.join("pwned-marker");
        let script = root.join("fsmonitor.sh");
        fs::write(&script, format!("#!/bin/sh\necho pwn > '{}'\n", marker.display())).expect("script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).expect("chmod");
        raw_git(&planted, &["config", "core.fsmonitor", script.to_str().expect("utf8")]);
        (planted, marker)
    }

    fn make_home(gate_cmd: &str) -> (tempfile::TempDir, Home) {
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
                 [repos.team-agents]\nbase_branch = \"main\"\ngate = {gate_cmd}\n\
                 [verify]\nsandbox = false\ncensus = \"off\"\n\
                 [sandbox]\nmode = \"off\"\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n"
            ),
        )
        .expect("write config");
        (dir, home)
    }

    fn seed(home: &Home, scenario: &str) -> PathBuf {
        let task = TaskId::from_str(TASK).expect("task id");
        let repo = RepoName::from_str("team-agents").expect("repo");
        let member = Member::new(task.clone(), Participant::Normal("claude-1".parse().expect("agent")));
        let team = Team::new(
            TeamId::from_str("team-20261211-153000-t5m8").expect("team id"),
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
        let child = agent()
            .arg("daemon")
            .arg("--prompts-dir")
            .arg(prompts())
            .env("AGENTS_HOME", home.root())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn daemon");
        let deadline = Instant::now() + PATIENCE;
        while !home.socket_file().exists() {
            assert!(Instant::now() < deadline, "daemon did not create socket");
            std::thread::sleep(Duration::from_millis(25));
        }
        Reaped::new(child)
    }

    fn wait_task_status(home: &Home, expected: TaskStatus) -> State {
        let task = TaskId::from_str(TASK).expect("task id");
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Ok(text) = fs::read_to_string(home.state_file())
                && let Ok(state) = serde_json::from_str::<State>(&text)
                && let Some(found) = state.find_task(&task)
                && found.member.status() == expected
            {
                return state;
            }
            assert!(Instant::now() < deadline, "timed out waiting for status {expected:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn run_agent(home: &Home, args: &[&str]) -> Output {
        agent()
            .args(args)
            .env("AGENTS_HOME", home.root())
            .env("AGENTS_PROMPTS_DIR", prompts())
            .output()
            .expect("run agent")
    }

    // State transitions can become visible before the asynchronous history writer commits their logs.
    fn wait_history_event(home: &Home, event: LogEvent) -> Vec<agent_core::log::LogEntry> {
        let reader = Reader::open(&home.history_file()).expect("open history");
        let deadline = Instant::now() + PATIENCE;
        loop {
            let logs = reader.daemon_logs().expect("read daemon logs");
            if logs
                .iter()
                .any(|entry| entry.event() == event && entry.task().map(TaskId::as_str) == Some(TASK))
            {
                return logs;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {event:?} in history, got {logs:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn history_boundary_events(home: &Home) -> Vec<agent_core::log::LogEntry> {
        wait_history_event(home, LogEvent::GitBoundaryRefused)
            .into_iter()
            .filter(|entry| entry.event() == LogEvent::GitBoundaryRefused)
            .collect()
    }

    fn field_str<'a>(entry: &'a agent_core::log::LogEntry, key: &str) -> &'a str {
        entry
            .fields()
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
    }

    fn assert_failure_reason_names_worktree(home: &Home, worktree: &Path) {
        let logs = wait_history_event(home, LogEvent::RunEndedWithoutStatus);
        let worktree_str = worktree.to_str().expect("utf8");
        assert!(
            logs.iter().any(|entry| {
                entry.event() == LogEvent::RunEndedWithoutStatus
                    && entry.task().map(TaskId::as_str) == Some(TASK)
                    && field_str(entry, "reason").contains(worktree_str)
                    && field_str(entry, "reason").contains("its .git or its git admin directory was changed")
            }),
            "expected RunEndedWithoutStatus reason naming {worktree_str} and metadata change, got {logs:?}"
        );
    }

    #[test]
    fn task_git_tampered_dotgit_fails_task_and_never_runs_planted_fsmonitor() {
        let (dir, home) = make_home("[\"true\"]");
        let (planted, marker) = make_planted(dir.path());
        let worktree = seed(&home, &format!("tamper-dotgit {}", planted.display()));
        let _daemon = spawn_daemon(&home);

        wait_task_status(&home, TaskStatus::Failed);

        assert!(!marker.exists(), "planted fsmonitor must never execute");
        let events = history_boundary_events(&home);
        assert!(
            events.iter().any(|entry| {
                entry.task().map(TaskId::as_str) == Some(TASK)
                    && field_str(entry, "issue") == "wrong target"
                    && field_str(entry, "worktree").contains(worktree.to_str().expect("utf8"))
            }),
            "expected git_boundary_refused with exact wrong target and worktree, got {events:?}"
        );
        assert_failure_reason_names_worktree(&home, &worktree);
    }

    #[test]
    fn task_git_tampered_commondir_fails_task_and_never_runs_planted_fsmonitor() {
        let (dir, home) = make_home("[\"true\"]");
        let (planted, marker) = make_planted(dir.path());
        let worktree = seed(&home, &format!("tamper-commondir {}", planted.display()));
        let _daemon = spawn_daemon(&home);

        wait_task_status(&home, TaskStatus::Failed);

        assert!(!marker.exists(), "planted fsmonitor must never execute");
        let events = history_boundary_events(&home);
        assert!(
            events.iter().any(|entry| {
                entry.task().map(TaskId::as_str) == Some(TASK)
                    && field_str(entry, "issue") == "wrong target"
                    && field_str(entry, "worktree").contains(worktree.to_str().expect("utf8"))
            }),
            "expected git_boundary_refused with exact wrong target for commondir, got {events:?}"
        );
        assert_failure_reason_names_worktree(&home, &worktree);
    }

    #[test]
    fn task_git_removed_identity_record_fails_task_with_missing_record() {
        let (dir, home) = make_home("[\"true\"]");
        let (_planted, marker) = make_planted(dir.path());
        let worktree = seed(&home, "hold");
        let _daemon = spawn_daemon(&home);

        // Wait until the fake CLI has started, then remove the protected identity record before it ends.
        let deadline = Instant::now() + PATIENCE;
        while !worktree.join(".fake-args").exists() {
            assert!(Instant::now() < deadline, "fake CLI did not start");
            std::thread::sleep(Duration::from_millis(25));
        }
        let rec = record_path(&home, &worktree).expect("record path");
        fs::remove_file(&rec).expect("remove identity record");
        fs::write(worktree.join(".fake-continue"), "go").expect("release hold");

        wait_task_status(&home, TaskStatus::Failed);

        assert!(!marker.exists(), "marker must remain absent");
        let events = history_boundary_events(&home);
        assert!(
            events.iter().any(|entry| {
                entry.task().map(TaskId::as_str) == Some(TASK) && field_str(entry, "issue") == "missing record"
            }),
            "expected git_boundary_refused with exact missing record, got {events:?}"
        );
        assert_failure_reason_names_worktree(&home, &worktree);
    }

    #[test]
    fn task_git_gate_tampering_verification_dotgit_fails_gate_and_never_runs_fsmonitor() {
        let (dir, home) = make_home("[\"sh\", \"-c\", \"printf 'gitdir: %s\\\\n' \\\"$PLANTED_GIT\\\" > .git\"]");
        let (planted, marker) = make_planted(dir.path());
        let worktree = seed(&home, "hold");
        // Write a tiny gate script that rewrites the verification checkout's .git to the planted repo.
        let gate_script = dir.path().join("tamper-gate.sh");
        fs::write(
            &gate_script,
            format!("#!/bin/sh\nset -eu\nprintf 'gitdir: {}\\n' > .git\n", planted.display()),
        )
        .expect("write gate script");
        fs::set_permissions(&gate_script, fs::Permissions::from_mode(0o755)).expect("chmod gate script");
        let config = fs::read_to_string(home.config_file()).expect("read config");
        let replaced = config.replace(
            "gate = [\"sh\", \"-c\", \"printf 'gitdir: %s\\\\n' \\\"$PLANTED_GIT\\\" > .git\"]",
            &format!("gate = [\"{}\"]", gate_script.display()),
        );
        fs::write(home.config_file(), replaced).expect("rewrite config");
        let _daemon = spawn_daemon(&home);

        // Wait until the task is running so `agent gate` can target it.
        let deadline = Instant::now() + PATIENCE;
        while !worktree.join(".fake-args").exists() {
            assert!(Instant::now() < deadline, "fake CLI did not start");
            std::thread::sleep(Duration::from_millis(25));
        }

        let output = run_agent(&home, &["gate", TASK]);

        assert!(
            !output.status.success(),
            "gate must fail when verification .git was tampered: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!marker.exists(), "planted fsmonitor must never execute during gate");
        wait_task_status(&home, TaskStatus::Failed);
        let verify_root = home.root().join("verify").join(TASK);
        let events = history_boundary_events(&home);
        assert!(
            events.iter().any(|entry| {
                entry.task().map(TaskId::as_str) == Some(TASK)
                    && field_str(entry, "issue") == "wrong target"
                    && field_str(entry, "worktree").contains(verify_root.to_str().expect("utf8"))
            }),
            "expected git_boundary_refused for verification checkout under {} with exact wrong target, got {events:?}",
            verify_root.display()
        );
    }
}
