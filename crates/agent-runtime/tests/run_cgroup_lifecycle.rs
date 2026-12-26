//! Integration tests for `Home` cgroup files and `RunEngine` per-run cgroup creation, wrapping, and teardown.

#[cfg(test)]
mod run_cgroup_lifecycle {
    use std::collections::BTreeMap;
    use std::fs;
    use std::num::NonZeroUsize;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use agent_core::cgroup::{RunLimits, run_cgroup_name};
    use agent_core::cli::{RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, Language, Secrets};
    use agent_core::ids::{Clock, RunId, TaskId};
    use agent_core::kinds::CliKind;
    use agent_core::state::Timestamp;
    use agent_runtime::cgroup::{CgroupTree, SetupOutcome, setup_tree};
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, RunEngine, RunJob, RunTimings, RunVerdict};
    use agent_runtime::store::{Home, StateStore};
    use tokio_util::sync::CancellationToken;

    struct FixedClock;

    impl Clock for FixedClock {
        fn now(&self) -> time::UtcDateTime {
            Timestamp::from_str("2026-12-18T10:00:00Z").expect("ts").as_utc()
        }
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().expect("utf8")).expect("abs")
    }

    fn fake_claude() -> String {
        format!("{}/tests/fixtures/run/fake-claude.sh", env!("CARGO_MANIFEST_DIR"))
    }

    fn make_fake_cgroup_tree(base: &Path, limits: RunLimits) -> Arc<CgroupTree> {
        let pid = std::process::id();
        fs::create_dir_all(base.join("daemon")).expect("mkdir daemon");
        fs::create_dir_all(base.join("runs")).expect("mkdir runs");
        fs::write(base.join("cgroup.procs"), format!("{pid}\n")).expect("write procs");
        fs::write(base.join("cgroup.controllers"), "memory cpu pids\n").expect("write controllers");
        fs::write(base.join("cgroup.subtree_control"), "").expect("write subtree");
        fs::write(base.join("daemon/cgroup.procs"), "").expect("write daemon procs");
        fs::write(base.join("runs/cgroup.subtree_control"), "").expect("write runs subtree");
        match setup_tree(base, pid, limits) {
            SetupOutcome::Applied(tree) => Arc::new(tree),
            SetupOutcome::NotApplied(err) => panic!("expected Applied fake tree, got {err}"),
        }
    }

    /// Writes a fake `agent` executable that records `sandbox-exec --cgroup <dir> ...`, writes `populated 0`
    /// into `<dir>/cgroup.events`, records `tasks/<task>/run-cgroup` while running, and then execs the target CLI.
    fn install_fake_agent_wrapper(bin_dir: &Path, record_file: &Path, run_cgroup_seen: &Path, task_cgroup_file: &Path) {
        fs::create_dir_all(bin_dir).expect("mkdir bin");
        let script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" > "{record}"
cg=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--cgroup" ]; then
    cg="$arg"
    break
  fi
  prev="$arg"
done
if [ -n "$cg" ]; then
  printf 'populated 0\n' > "$cg/cgroup.events"
fi
if [ -f "{task_cg}" ]; then
  cp "{task_cg}" "{seen}"
fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--" ]; then
    shift
    break
  fi
  shift
done
exec "$@"
"#,
            record = record_file.display(),
            task_cg = task_cgroup_file.display(),
            seen = run_cgroup_seen.display(),
        );
        let path = bin_dir.join("agent");
        fs::write(&path, script).expect("write fake agent");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod fake agent");
    }

    async fn build_engine(
        home_dir: &Path,
        bin_dir: &Path,
        cli_bin: &str,
        tree: Option<Arc<CgroupTree>>,
    ) -> (Home, RunEngine) {
        let home = Home::new(&abs(home_dir));
        let store = Arc::new(StateStore::open(home.clone()).await.expect("open store"));
        let config = Config::from_toml_str(&format!(
        "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{cli_bin}\"\n[sandbox]\nmode = \"off\"\n"
    ))
    .expect("config");
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .expect("prompts");
        let mut engine = RunEngine::new(EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(Secrets::parse("", 0o600).expect("secrets")),
            supervisor: Supervisor::new(NonZeroUsize::new(4).expect("nz")),
            clock: SharedClock::new(FixedClock),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(5),
                stop_grace: Duration::from_secs(2),
            },
            agent_binary_dir: abs(bin_dir),
        });
        if let Some(tree) = tree {
            engine = engine.with_cgroup_tree(tree);
        }
        (home, engine)
    }

    fn sample_job(task: TaskId, run: RunId, worktree: &Path, extra_args: CliArgs) -> RunJob {
        RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task,
            run,
            cli: CliKind::Claude,
            model: None,
            extra_args,
            mode: RunMode::New {
                session_id: SessionId::from_str("0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07").expect("sid"),
            },
            prompt: "say done".to_owned(),
            working_dir: abs(worktree),
            identity: CommitIdentity::new("Agent".to_owned(), "agent@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        }
    }

    #[test]
    fn home_cgroup_file_paths_match_expected_layout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = Home::new(&abs(dir.path()));
        let task = TaskId::from_str("task-20261218-100000-aaaa").expect("task");

        assert_eq!(
            home.task_run_cgroup_file(&task),
            home.task_dir(&task).join("run-cgroup")
        );
        assert_eq!(home.run_limits_status_file(), home.root().join("run-limits-status"));
    }

    #[tokio::test]
    async fn run_engine_with_cgroup_creates_wraps_finishes_and_preserves_verdict_on_failed_rmdir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("home");
        let bin_dir = dir.path().join("bin");
        let worktree = dir.path().join("work");
        let cg_base = dir.path().join("cg");
        fs::create_dir_all(&worktree).expect("mkdir work");

        let limits = RunLimits {
            memory_max_mib: 0,
            cpu_percent: 0,
            tasks_max: 32,
        };
        let tree = make_fake_cgroup_tree(&cg_base, limits);
        let task = TaskId::from_str("task-20261218-100000-bbbb").expect("task");
        let run = RunId::from_str("run-20261218-100000-cccc").expect("run");

        let (home, engine) = build_engine(&home_dir, &bin_dir, &fake_claude(), Some(tree)).await;
        let record_file = dir.path().join("wrapper-args.txt");
        let seen_cgroup = dir.path().join("seen-run-cgroup.txt");
        install_fake_agent_wrapper(&bin_dir, &record_file, &seen_cgroup, &home.task_run_cgroup_file(&task));

        fs::write(worktree.join(".fake-scenario"), "done\n").expect("write fake scenario");
        let job = sample_job(
            task.clone(),
            run.clone(),
            &worktree,
            CliArgs::try_from(Vec::<String>::new()).expect("args"),
        );
        let captured_logs = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let logs_sink = Arc::clone(&captured_logs);
        let layer = agent_runtime::history::HistoryLayer::new(
            agent_core::log::LogLevel::Warn,
            SharedClock::new(FixedClock),
            Secrets::parse("", 0o600).expect("secrets"),
            None,
        );
        layer.with_stderr_sink(Arc::new(move |line: &str| {
            logs_sink.lock().expect("lock logs").push(line.to_owned());
        }));
        let dispatch = tracing::Dispatch::new(tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::registry(),
            layer,
        ));
        let verdict = agent_runtime::history::Scoped::new(engine.run(job, &CancellationToken::new()), dispatch)
            .await
            .expect("run must succeed even when fake-dir rmdir fails with ENOTEMPTY");

        assert!(
            matches!(verdict, RunVerdict::Finished(_)),
            "expected Finished verdict, got {verdict:?}"
        );
        let finish_failures = captured_logs
            .lock()
            .expect("lock logs")
            .iter()
            .filter(|line| {
                line.contains(agent_core::log::LogEvent::RunCgroupFailed.as_str())
                    && line.contains("failed to finish run cgroup")
            })
            .count();
        assert_eq!(
            finish_failures, 1,
            "expected exactly one run_cgroup_failed log event on failed finish"
        );

        let expected_cg: PathBuf = cg_base.join("runs").join(run_cgroup_name(&task, &run));
        let recorded = fs::read_to_string(&record_file).expect("wrapper must have been invoked");
        let lines: Vec<&str> = recorded.lines().collect();
        assert_eq!(
            lines.get(..4),
            Some(["sandbox-exec", "--cgroup", expected_cg.to_str().expect("utf8"), "--"].as_slice())
        );
        assert_eq!(
            fs::read_to_string(expected_cg.join("pids.max")).expect("pids.max written"),
            "32\n"
        );
        assert_eq!(
            fs::read_to_string(expected_cg.join("cgroup.kill")).expect("cgroup.kill written on finish"),
            "1\n"
        );
        assert_eq!(
            fs::read_to_string(&seen_cgroup)
                .expect("run-cgroup file visible while running")
                .trim(),
            expected_cg.to_str().expect("utf8")
        );
        assert!(
            !home.task_run_cgroup_file(&task).exists(),
            "run-cgroup file must be removed after run finishes"
        );
    }

    #[tokio::test]
    async fn run_engine_finishes_cgroup_when_run_is_stopped_by_cancel() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("home");
        let bin_dir = dir.path().join("bin");
        let worktree = dir.path().join("work");
        let cg_base = dir.path().join("cg");
        fs::create_dir_all(&worktree).expect("mkdir work");

        let limits = RunLimits {
            memory_max_mib: 0,
            cpu_percent: 0,
            tasks_max: 16,
        };
        let tree = make_fake_cgroup_tree(&cg_base, limits);
        let task = TaskId::from_str("task-20261218-100000-dddd").expect("task");
        let run = RunId::from_str("run-20261218-100000-eeee").expect("run");

        let (home, engine) = build_engine(&home_dir, &bin_dir, &fake_claude(), Some(tree)).await;
        let record_file = dir.path().join("wrapper-args.txt");
        let seen_cgroup = dir.path().join("seen-run-cgroup.txt");
        install_fake_agent_wrapper(&bin_dir, &record_file, &seen_cgroup, &home.task_run_cgroup_file(&task));

        let cancel = CancellationToken::new();
        let cancel_bg = cancel.clone();
        let expected_cg: PathBuf = cg_base.join("runs").join(run_cgroup_name(&task, &run));
        let events_file = expected_cg.join("cgroup.events");
        let waiter = tokio::spawn(async move {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !events_file.exists() {
                assert!(Instant::now() < deadline, "timed out waiting for fake wrapper to start");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            cancel_bg.cancel();
        });

        fs::write(worktree.join(".fake-scenario"), "hang\n").expect("write fake scenario");
        let job = sample_job(
            task.clone(),
            run.clone(),
            &worktree,
            CliArgs::try_from(Vec::<String>::new()).expect("args"),
        );
        let verdict = engine
            .run(job, &cancel)
            .await
            .expect("cancelled run returns Interrupted");
        waiter.await.expect("waiter task");

        assert!(
            matches!(verdict, RunVerdict::Interrupted { .. }),
            "expected Interrupted verdict, got {verdict:?}"
        );
        assert_eq!(
            fs::read_to_string(expected_cg.join("cgroup.kill")).expect("cgroup.kill written on daemon stop"),
            "1\n"
        );
        assert!(
            !home.task_run_cgroup_file(&task).exists(),
            "run-cgroup file must be removed after daemon stop"
        );
    }

    #[tokio::test]
    async fn run_engine_fails_with_cgroup_create_and_never_starts_cli_when_runs_dir_is_blocked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("home");
        let bin_dir = dir.path().join("bin");
        let worktree = dir.path().join("work");
        let cg_base = dir.path().join("cg");
        fs::create_dir_all(&worktree).expect("mkdir work");

        let limits = RunLimits {
            memory_max_mib: 0,
            cpu_percent: 0,
            tasks_max: 32,
        };
        let tree = make_fake_cgroup_tree(&cg_base, limits);
        // Replace runs/ with a regular file so create_run fails with ENOTDIR before spawn.
        fs::remove_dir_all(cg_base.join("runs")).expect("remove runs dir");
        fs::write(cg_base.join("runs"), "blocked\n").expect("write blocking file");

        let cli_ran = dir.path().join("cli-ran.txt");
        let cli_path = dir.path().join("sentinel-cli.sh");
        fs::write(
            &cli_path,
            format!("#!/usr/bin/env bash\necho ran > \"{}\"\n", cli_ran.display()),
        )
        .expect("write sentinel cli");
        fs::set_permissions(&cli_path, fs::Permissions::from_mode(0o755)).expect("chmod sentinel cli");

        let task = TaskId::from_str("task-20261218-100000-eeee").expect("task");
        let run = RunId::from_str("run-20261218-100000-ffff").expect("run");
        let (_home, engine) = build_engine(&home_dir, &bin_dir, cli_path.to_str().expect("utf8"), Some(tree)).await;
        let job = sample_job(
            task.clone(),
            run,
            &worktree,
            CliArgs::try_from(Vec::<String>::new()).expect("args"),
        );

        let err = engine
            .run(job, &CancellationToken::new())
            .await
            .expect_err("run must fail when cgroup creation fails");
        assert!(
            matches!(&err, agent_runtime::run::RunError::CgroupCreate { task: failed_task, .. } if *failed_task == task),
            "expected RunError::CgroupCreate for {task}, got {err:?}"
        );
        assert!(
            !cli_ran.exists(),
            "CLI must never be started when cgroup creation fails"
        );
    }

    #[tokio::test]
    async fn run_engine_clears_stale_run_cgroup_marker_before_non_cgroup_run() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("home");
        let bin_dir = dir.path().join("bin");
        let worktree = dir.path().join("work");
        fs::create_dir_all(&worktree).expect("mkdir work");

        let task = TaskId::from_str("task-20261218-100000-gggg").expect("task");
        let run = RunId::from_str("run-20261218-100000-hhhh").expect("run");
        let (home, engine) = build_engine(&home_dir, &bin_dir, &fake_claude(), None).await;
        let marker = home.task_run_cgroup_file(&task);
        fs::create_dir_all(marker.parent().expect("parent")).expect("mkdir task");
        fs::write(&marker, "/sys/fs/cgroup/runs/stale-run\n").expect("write stale marker");

        fs::write(worktree.join(".fake-scenario"), "done\n").expect("write fake scenario");
        let job = sample_job(
            task.clone(),
            run,
            &worktree,
            CliArgs::try_from(Vec::<String>::new()).expect("args"),
        );
        let verdict = engine
            .run(job, &CancellationToken::new())
            .await
            .expect("non-cgroup run succeeds");
        assert!(matches!(verdict, RunVerdict::Finished(_)));
        assert!(
            !marker.exists(),
            "stale run-cgroup marker must be cleared before a non-cgroup run"
        );
    }
}
