//! Process tests for daemon startup cgroup setup, `agent debug` run limits lines, `agent status <task>` cgroup line,
//! and real-cgroupfs fake CLI execution (falling back to asserting "not applied" when `/sys/fs/cgroup` is not writable).

#[cfg(test)]
#[path = "support/recorded_worktree.rs"]
mod recorded_worktree;

#[cfg(test)]
mod daemon_run_limits_process {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::str::FromStr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use agent_core::config::AbsolutePath;
    use agent_core::ids::TaskId;
    use agent_runtime::store::Home;
    use rustix::process::{Pid, Signal};

    const PATIENCE: Duration = Duration::from_secs(30);
    const TEAM: &str = "team-20261218-100000-cg01";
    const TASK: &str = "task-20261218-100000-cg01";

    struct Daemon(Option<Child>);

    impl Drop for Daemon {
        fn drop(&mut self) {
            if let Some(child) = self.0.as_mut() {
                let _ignored_kill = child.kill();
                let _ignored_wait = child.wait();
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

    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn stop(mut daemon: Daemon) -> Output {
        let child = daemon.0.take().expect("daemon running");
        let pid = Pid::from_raw(i32::try_from(child.id()).expect("pid")).expect("nonzero");
        rustix::process::kill_process(pid, Signal::TERM).expect("SIGTERM");
        child.wait_with_output().expect("wait daemon")
    }

    fn start_daemon(home: &Home) -> Daemon {
        Daemon(Some(
            agent()
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(prompts())
                .env("AGENTS_HOME", home.root())
                .env_remove("AGENT_RUN_HOME")
                .env_remove("AGENT_RUN_TASK")
                .env_remove("AGENT_RUN_TOKEN")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn daemon"),
        ))
    }

    fn start_daemon_in_cgroup(home: &Home, cgroup_dir: &Path) -> Daemon {
        Daemon(Some(
            agent()
                .arg("sandbox-exec")
                .arg("--cgroup")
                .arg(cgroup_dir)
                .arg("--")
                .arg(env!("CARGO_BIN_EXE_agent"))
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(prompts())
                .env("AGENTS_HOME", home.root())
                .env_remove("AGENT_RUN_HOME")
                .env_remove("AGENT_RUN_TASK")
                .env_remove("AGENT_RUN_TOKEN")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn daemon in isolated cgroup"),
        ))
    }

    fn has_controller(path: &Path, name: &str) -> bool {
        fs::read_to_string(path).is_ok_and(|text| text.split_whitespace().any(|ctrl| ctrl == name))
    }

    fn remove_cgroup_dir(dir: &Path) {
        if !dir.exists() {
            return;
        }
        let kill_file = dir.join("cgroup.kill");
        if kill_file.exists() {
            let _ignored = fs::write(&kill_file, "1\n");
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if fs::remove_dir(dir).is_ok() || !dir.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ignored = fs::remove_dir(dir);
    }

    /// Temporary isolated cgroup v2 directory with `pids` delegated so the spawned daemon is the sole
    /// process in its cgroup (passing `check_own_cgroup`) when the environment exposes a writable cgroupfs.
    struct IsolatedTestCgroup {
        dir: PathBuf,
    }

    impl IsolatedTestCgroup {
        fn try_create() -> Option<Self> {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let self_base = agent_runtime::cgroup::daemon_cgroup_base().ok()?;
            let name = format!(
                "agent-test-run-limits-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            );

            // 1. Direct child when our cgroup already delegates `pids`.
            if let Some(cg) = Self::try_child_with_pids(&self_base, &name) {
                return Some(cg);
            }
            // 2. Sibling under parent when our process already lives in a leaf whose parent delegates `pids`.
            if let Some(parent) = self_base.parent()
                && parent.starts_with("/sys/fs/cgroup")
                && let Some(cg) = Self::try_child_with_pids(parent, &name)
            {
                return Some(cg);
            }
            // 3. Fresh writable delegated cgroup where `pids` is available in `cgroup.controllers`.
            if !has_controller(&self_base.join("cgroup.controllers"), "pids") {
                return None;
            }
            if fs::write(self_base.join("cgroup.subtree_control"), "+pids\n").is_ok()
                && let Some(cg) = Self::try_child_with_pids(&self_base, &name)
            {
                return Some(cg);
            }
            // Non-root cgroups enforce the no-internal-processes rule: move current PIDs into a leaf first.
            let runner = self_base.join("agent-test-runner");
            if !runner.exists() && fs::create_dir(&runner).is_err() {
                return None;
            }
            let procs_text = fs::read_to_string(self_base.join("cgroup.procs")).ok()?;
            let pids = agent_core::cgroup::parse_cgroup_procs(&procs_text).ok()?;
            let runner_procs = runner.join("cgroup.procs");
            for pid in pids {
                if let Err(err) = fs::write(&runner_procs, format!("{pid}\n"))
                    && err.raw_os_error() != Some(rustix::io::Errno::SRCH.raw_os_error())
                {
                    return None;
                }
            }
            if fs::write(self_base.join("cgroup.subtree_control"), "+pids\n").is_err() {
                return None;
            }
            Self::try_child_with_pids(&self_base, &name)
        }

        fn try_child_with_pids(parent: &Path, name: &str) -> Option<Self> {
            if !has_controller(&parent.join("cgroup.subtree_control"), "pids") {
                return None;
            }
            let child = parent.join(name);
            fs::create_dir(&child).ok()?;
            if has_controller(&child.join("cgroup.controllers"), "pids") {
                Some(Self { dir: child })
            } else {
                let _ignored = fs::remove_dir(&child);
                None
            }
        }

        fn path(&self) -> &Path {
            &self.dir
        }
    }

    impl Drop for IsolatedTestCgroup {
        fn drop(&mut self) {
            for sub in ["runs", "daemon"] {
                remove_cgroup_dir(&self.dir.join(sub));
            }
            remove_cgroup_dir(&self.dir);
        }
    }

    fn make_home(extra_limits: &str, cli_bin: &str) -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = Home::new(&abs(dir.path()));
        fs::write(
            home.config_file(),
            format!(
                "[agents.claude-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n\
                 [binaries]\nclaude = \"{cli_bin}\"\n\
                 [sandbox]\nmode = \"off\"\n\
                 [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n\
                 [limits]\n{extra_limits}\n"
            ),
        )
        .expect("write config");
        let secrets = home.root().join("secrets.toml");
        fs::write(&secrets, "").expect("write secrets");
        fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).expect("chmod secrets");
        (dir, home)
    }

    fn seed_solo_task(home: &Home) -> PathBuf {
        use agent_core::config::RepoName;
        use agent_core::ids::TeamId;
        use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};

        let task = TaskId::from_str(TASK).expect("task");
        let repo = RepoName::from_str("team-agents").expect("repo");
        let member = Member::new(task.clone(), Participant::Normal("claude-1".parse().expect("agent")));
        let team = Team::new(
            TeamId::from_str(TEAM).expect("team"),
            repo.clone(),
            Timestamp::from_str("2026-12-18T10:00:00Z").expect("ts"),
            MergeMode::Autopilot,
            TaskListText::new("Build it.\n\n1. Feature\n[ ] 1.1 Item\n    Do it.\n".to_owned()).expect("list"),
            Crew::solo(member).expect("solo"),
        );
        let mut state = State::new();
        state.insert_team(team).expect("insert team");
        fs::write(home.state_file(), state.to_json().expect("state json")).expect("write state");
        let worktree = home.worktree_dir(&repo, &task);
        super::recorded_worktree::create(home, &worktree, "cgroup test\n");
        worktree
    }

    fn run_debug_summary(home: &Home, bundle_dir: &Path) -> String {
        let out = agent()
            .arg("debug")
            .arg("--team")
            .arg(TEAM)
            .arg("--out")
            .arg(bundle_dir)
            .env("AGENTS_HOME", home.root())
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .output()
            .expect("run debug");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let mut stack = vec![bundle_dir.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).expect("read_dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.file_name().is_some_and(|n| n == "SUMMARY.md") {
                    return fs::read_to_string(&path).expect("read SUMMARY.md");
                }
            }
        }
        panic!("SUMMARY.md not found under {}", bundle_dir.display());
    }

    fn install_probe_cli(path: &Path, probe_out: &Path, pids_max_out: &Path, fake_claude: &str) {
        let script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
cat /proc/self/cgroup > "{probe}"
rel=$(awk -F: '$1 == "0" {{ print $3 }}' /proc/self/cgroup)
if [[ -n "$rel" && -r "/sys/fs/cgroup$rel/pids.max" ]]; then
    printf '%s\n%s\n' "/sys/fs/cgroup$rel" "$(cat "/sys/fs/cgroup$rel/pids.max")" > "{pids_out}"
fi
exec "{fake}" "$@"
"#,
            probe = probe_out.display(),
            pids_out = pids_max_out.display(),
            fake = fake_claude,
        );
        fs::write(path, script).expect("write probe cli");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod probe cli");
    }

    #[test]
    fn daemon_with_zero_run_limits_runs_baseline_and_debug_reports_none() {
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        let (dir, home) = make_home("", &fake);
        let worktree = seed_solo_task(&home);
        fs::write(worktree.join(".fake-scenario"), "done\n").expect("scenario");

        let daemon = start_daemon(&home);
        eventually("daemon socket", || home.socket_file().exists());
        eventually("task done", || {
            fs::read_to_string(home.state_file()).is_ok_and(|s| s.contains("\"status\": \"done\""))
        });

        assert!(
            !home.run_limits_status_file().exists(),
            "zero limits must not write run-limits-status"
        );
        let summary = run_debug_summary(&home, &dir.path().join("bundle"));
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        assert!(
            summary.contains("run limits: none"),
            "expected `run limits: none` in debug summary:\n{summary}"
        );
    }

    #[test]
    fn daemon_with_run_limits_applies_real_cgroup_or_logs_and_notifies_not_applied_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        let probe_cli = dir.path().join("probe-cli.sh");
        let probe_out = dir.path().join("proc-cgroup.txt");
        let pids_max_out = dir.path().join("pids-max.txt");
        install_probe_cli(&probe_cli, &probe_out, &pids_max_out, &fake);

        let (home_dir, home) = make_home("run_tasks_max = 32", probe_cli.to_str().expect("utf8"));
        let worktree = seed_solo_task(&home);
        fs::write(worktree.join(".fake-scenario"), "done\n").expect("scenario");

        let isolated = IsolatedTestCgroup::try_create();
        let daemon = match &isolated {
            Some(cg) => start_daemon_in_cgroup(&home, cg.path()),
            None => start_daemon(&home),
        };
        eventually("daemon socket", || home.socket_file().exists());
        eventually("task done", || {
            fs::read_to_string(home.state_file()).is_ok_and(|s| s.contains("\"status\": \"done\""))
        });

        let summary = run_debug_summary(&home, &home_dir.path().join("bundle"));
        let status_file = home.run_limits_status_file();
        let status_text = fs::read_to_string(&status_file).expect("run-limits-status must be written");
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        if let Some(cg) = &isolated {
            assert!(
                status_text.contains("(applied:"),
                "writable delegated cgroup {} must apply run limits, got: {status_text}",
                cg.path().display()
            );
            let proc_cg = fs::read_to_string(&probe_out).expect("probe cgroup output");
            assert!(
                proc_cg.contains(&format!("runs/{TASK}-")),
                "expected child cgroup under runs/{TASK}-, got: {proc_cg}"
            );
            let pids_info = fs::read_to_string(&pids_max_out).expect("probe pids.max output");
            let mut lines = pids_info.lines();
            let cgroup_dir = Path::new(lines.next().expect("cgroup dir line"));
            let pids_max = lines.next().expect("pids.max line").trim();
            assert_eq!(pids_max, "32", "expected pids.max = 32 inside run cgroup");
            assert!(
                !cgroup_dir.exists(),
                "run cgroup directory {} must be removed after the run ends",
                cgroup_dir.display()
            );
            assert!(
                summary.contains("run limits: tasks=32 (applied:"),
                "debug summary must show applied limits:\n{summary}"
            );
        } else {
            assert!(
                status_text.starts_with("run limits: not applied ("),
                "unexpected status line: {status_text}"
            );
            assert!(
                summary.contains("run limits: not applied ("),
                "debug summary must show not applied reason:\n{summary}"
            );
            let logs = agent_runtime::history::Reader::open(&home.history_file())
                .expect("open history.db")
                .daemon_logs()
                .expect("read daemon_logs");
            let not_applied_logs: Vec<_> = logs
                .iter()
                .filter(|row| row.event() == agent_core::log::LogEvent::RunLimitsNotApplied)
                .collect();
            assert_eq!(
                not_applied_logs.len(),
                1,
                "expected exactly one run_limits_not_applied log event in history.db"
            );
            assert!(
                not_applied_logs[0].fields().contains_key("reason"),
                "expected reason field in run_limits_not_applied log: {:?}",
                not_applied_logs[0]
            );
            let notif_dir = home.root().join("notifications");
            let notices: Vec<PathBuf> = fs::read_dir(&notif_dir)
                .expect("notifications dir")
                .map(|e| e.expect("entry").path())
                .filter(|p| fs::read_to_string(p).is_ok_and(|t| t.contains("run limits: not applied (")))
                .collect();
            assert_eq!(notices.len(), 1, "expected exactly one not-applied notification");
        }
    }

    #[test]
    fn agent_status_task_shows_cgroup_line_when_run_cgroup_file_exists() {
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        let (_dir, home) = make_home("", &fake);
        let worktree = seed_solo_task(&home);
        fs::write(worktree.join(".fake-scenario"), "hold\n").expect("scenario");

        let task_id = TaskId::from_str(TASK).expect("task");
        let cgroup_marker = home.task_run_cgroup_file(&task_id);

        let daemon = start_daemon(&home);
        eventually("daemon socket", || home.socket_file().exists());
        let runs_dir = home.task_dir(&task_id).join("runs");
        eventually("task running and CLI spawned", || {
            let running = fs::read_to_string(home.state_file()).is_ok_and(|s| s.contains("\"status\": \"running\""));
            let spawned = fs::read_dir(&runs_dir).is_ok_and(|entries| {
                entries
                    .filter_map(Result::ok)
                    .any(|entry| fs::metadata(entry.path().join("out.jsonl")).is_ok_and(|meta| meta.len() > 0))
            });
            running && spawned
        });
        fs::create_dir_all(cgroup_marker.parent().expect("parent")).expect("mkdir task");
        fs::write(&cgroup_marker, "/sys/fs/cgroup/runs/task-20261218-100000-cg01-run-1\n").expect("write run-cgroup");

        let out = agent()
            .arg("status")
            .arg(TASK)
            .env("AGENTS_HOME", home.root())
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .output()
            .expect("run status");
        fs::write(worktree.join(".fake-continue"), "").expect("continue");
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(
            stdout.contains("cgroup: /sys/fs/cgroup/runs/task-20261218-100000-cg01-run-1"),
            "expected cgroup line in `agent status {TASK}` output:\n{stdout}"
        );
    }

    #[test]
    fn daemon_startup_clears_stale_run_limits_status_when_all_run_keys_are_zero() {
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        let (_dir, home) = make_home("", &fake);
        fs::write(
            home.run_limits_status_file(),
            "run limits: tasks=32 (applied: /sys/fs/cgroup/stale)\n",
        )
        .expect("write stale run-limits-status");

        let daemon = start_daemon(&home);
        eventually("daemon socket", || home.socket_file().exists());
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        assert!(
            !home.run_limits_status_file().exists(),
            "daemon startup with all zero run_* keys must remove stale run-limits-status"
        );
    }

    #[test]
    fn daemon_startup_clears_stale_run_cgroup_and_status_hides_cgroup_when_task_not_running() {
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        let (_dir, home) = make_home("", &fake);
        let worktree = seed_solo_task(&home);
        fs::write(worktree.join(".fake-scenario"), "done\n").expect("scenario");

        let task_id = TaskId::from_str(TASK).expect("task");
        let cgroup_marker = home.task_run_cgroup_file(&task_id);
        fs::create_dir_all(cgroup_marker.parent().expect("parent")).expect("mkdir task");
        fs::write(&cgroup_marker, "/sys/fs/cgroup/runs/stale-before-start\n").expect("write stale run-cgroup");

        let daemon = start_daemon(&home);
        eventually("daemon socket", || home.socket_file().exists());
        eventually("task done", || {
            fs::read_to_string(home.state_file()).is_ok_and(|s| s.contains("\"status\": \"done\""))
        });

        assert!(
            !cgroup_marker.exists(),
            "stale run-cgroup marker must be cleared on daemon startup / before non-cgroup run"
        );

        // Even if a stale marker appears while the task is done (non-running), `agent status <task>` must not show it.
        fs::write(&cgroup_marker, "/sys/fs/cgroup/runs/stale-while-done\n").expect("write stale marker while done");
        let out = agent()
            .arg("status")
            .arg(TASK)
            .env("AGENTS_HOME", home.root())
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .output()
            .expect("run status");
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(
            !stdout.contains("cgroup:"),
            "`agent status {TASK}` must not print cgroup: for a non-running task:\n{stdout}"
        );
    }
}
