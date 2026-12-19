//! Process tests for `agent status <task>` `limit:` line and real-cgroupfs OOM reporting in notice, status, and log.

#[cfg(test)]
#[path = "support/recorded_worktree.rs"]
mod recorded_worktree;

#[cfg(test)]
mod daemon_run_limit_hit_process {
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
    const TEAM: &str = "team-20261218-100000-lh01";
    const TASK: &str = "task-20261218-100000-lh01";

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

    fn remove_cgroup_tree(dir: &Path) {
        if !dir.exists() {
            return;
        }
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    remove_cgroup_tree(&entry.path());
                }
            }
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

    /// Temporary isolated cgroup v2 directory with `memory` already delegated by an ancestor.
    struct IsolatedMemoryCgroup {
        dir: PathBuf,
    }

    impl IsolatedMemoryCgroup {
        fn try_create() -> Option<Self> {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let self_base = agent_runtime::cgroup::daemon_cgroup_base().ok()?;
            let name = format!(
                "agent-test-oom-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            );
            if let Some(cg) = Self::try_child_with_memory(&self_base, &name) {
                return Some(cg);
            }
            if let Some(parent) = self_base.parent()
                && parent.starts_with("/sys/fs/cgroup")
                && let Some(cg) = Self::try_child_with_memory(parent, &name)
            {
                return Some(cg);
            }
            None
        }

        fn try_child_with_memory(parent: &Path, name: &str) -> Option<Self> {
            if !has_controller(&parent.join("cgroup.subtree_control"), "memory") {
                return None;
            }
            let child = parent.join(name);
            fs::create_dir(&child).ok()?;
            if has_controller(&child.join("cgroup.controllers"), "memory") {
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

    impl Drop for IsolatedMemoryCgroup {
        fn drop(&mut self) {
            remove_cgroup_tree(&self.dir);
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
        super::recorded_worktree::create(home, &worktree, "oom test\n");
        worktree
    }

    fn run_status_task(home: &Home) -> String {
        let out = agent()
            .arg("status")
            .arg(TASK)
            .env("AGENTS_HOME", home.root())
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .output()
            .expect("run status");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Fake CLI that allocates 128 MiB of touched memory when `trigger_oom` is `true` (exceeding a tiny `run_memory_max_mib`),
    /// or delegates to `fake-claude.sh` otherwise.
    fn install_oom_alloc_cli(path: &Path, fake_claude: &str, trigger_oom: bool) {
        let body = if trigger_oom {
            r"#!/usr/bin/env bash
set -euo pipefail
python3 -c 'b = bytearray(128 * 1024 * 1024)
for i in range(0, len(b), 4096):
    b[i] = 1
'
"
            .to_owned()
        } else {
            format!("#!/usr/bin/env bash\nset -euo pipefail\nexec \"{fake_claude}\" \"$@\"\n")
        };
        fs::write(path, body).expect("write oom cli");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod oom cli");
    }

    #[test]
    fn agent_status_task_shows_limit_hit_line_when_marker_exists_and_hides_when_absent() {
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        let (_dir, home) = make_home("", &fake);
        let worktree = seed_solo_task(&home);
        fs::write(worktree.join(".fake-scenario"), "done\n").expect("scenario");

        let daemon = start_daemon(&home);
        eventually("daemon socket", || home.socket_file().exists());
        eventually("task done", || {
            fs::read_to_string(home.state_file()).is_ok_and(|s| s.contains("\"status\": \"done\""))
        });

        let without_marker = run_status_task(&home);
        assert!(
            !without_marker.contains("limit:"),
            "`agent status {TASK}` must omit limit: when run-limit-hit is absent:\n{without_marker}"
        );

        let task = TaskId::from_str(TASK).expect("task");
        let marker = home.task_run_limit_hit_file(&task);
        fs::create_dir_all(marker.parent().expect("parent")).expect("mkdir task");
        fs::write(&marker, "the run went over its memory limit of 64 MiB\n").expect("write run-limit-hit");

        let with_marker = run_status_task(&home);
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        assert!(
            with_marker.contains("limit: the run went over its memory limit of 64 MiB"),
            "expected limit: line in `agent status {TASK}`:\n{with_marker}"
        );
    }

    #[test]
    fn daemon_with_memory_limit_reports_oom_in_notice_status_and_log_when_writable() {
        let isolated = IsolatedMemoryCgroup::try_create();
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        let cli_dir = tempfile::tempdir().expect("cli tempdir");
        let cli_path = cli_dir.path().join("oom-alloc-cli.sh");
        install_oom_alloc_cli(&cli_path, &fake, isolated.is_some());

        let (_home_dir, home) = make_home("run_memory_max_mib = 16", cli_path.to_str().expect("utf8"));
        let worktree = seed_solo_task(&home);
        fs::write(worktree.join(".fake-scenario"), "done\n").expect("scenario");

        let daemon = match &isolated {
            Some(cg) => start_daemon_in_cgroup(&home, cg.path()),
            None => start_daemon(&home),
        };
        eventually("daemon socket", || home.socket_file().exists());

        if let Some(cg) = &isolated {
            eventually("task failed after OOM", || {
                fs::read_to_string(home.state_file()).is_ok_and(|s| s.contains("\"status\": \"failed\""))
            });
            let status_out = run_status_task(&home);
            let ended = stop(daemon);
            assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

            let expected = "the run went over its memory limit of 16 MiB";
            assert!(
                status_out.contains(expected),
                "writable delegated cgroup {} must report OOM in `agent status {TASK}`:\n{status_out}",
                cg.path().display()
            );

            let logs = agent_runtime::history::Reader::open(&home.history_file())
                .expect("open history.db")
                .daemon_logs()
                .expect("read daemon_logs");
            assert!(
                logs.iter().any(|row| {
                    row.event() == agent_core::log::LogEvent::RunEnded
                        && row
                            .fields()
                            .get("limit_hit")
                            .and_then(|v| v.as_str())
                            .is_some_and(|s| s == expected)
                }),
                "expected run_ended log event with limit_hit = `{expected}` in history.db"
            );

            let notif_dir = home.root().join("notifications");
            let notices: Vec<String> = fs::read_dir(&notif_dir)
                .expect("notifications dir")
                .map(|e| fs::read_to_string(e.expect("entry").path()).expect("read notice"))
                .collect();
            assert!(
                notices.iter().any(|text| text.contains(expected)),
                "expected notification mentioning `{expected}`, got:\n{notices:?}"
            );
        } else {
            eventually("task done", || {
                fs::read_to_string(home.state_file()).is_ok_and(|s| s.contains("\"status\": \"done\""))
            });
            let status_text = fs::read_to_string(home.run_limits_status_file()).expect("run-limits-status");
            let ended = stop(daemon);
            assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
            assert!(
                status_text.starts_with("run limits: not applied ("),
                "unexpected status line when cgroupfs is not writable/delegated: {status_text}"
            );
        }
    }
}
