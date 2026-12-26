//! Integration tests for `Home::task_run_limit_hit_file` and `RunEngine` recording/clearing of cgroup limit hits.

#[cfg(test)]
mod run_limit_hit {
    use std::collections::BTreeMap;
    use std::fs;
    use std::num::NonZeroUsize;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    use agent_core::cgroup::{RunLimitHit, RunLimits};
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
    use agent_runtime::run::{EngineParts, RunEngine, RunError, RunJob, RunTimings, RunVerdict};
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

    /// Writes a fake `agent` executable that populates `cgroup.events`, `memory.events`, and `pids.events`
    /// in the run's cgroup directory and then execs the target CLI.
    fn install_fake_agent_wrapper(bin_dir: &Path, oom_kill: u64, pids_max: u64) {
        fs::create_dir_all(bin_dir).expect("mkdir bin");
        let script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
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
  printf 'low 0\nhigh 0\nmax 0\noom 0\noom_kill {oom_kill}\n' > "$cg/memory.events"
  printf 'max {pids_max}\n' > "$cg/pids.events"
fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--" ]; then
    shift
    break
  fi
  shift
done
exec "$@"
"#
        );
        let path = bin_dir.join("agent");
        fs::write(&path, script).expect("write fake agent");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod fake agent");
    }

    fn install_script_cli(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/usr/bin/env bash\n{body}\n")).expect("write cli");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod cli");
        path
    }

    async fn build_engine(
        home_dir: &Path,
        bin_dir: &Path,
        cli_bin: &str,
        limits: RunLimits,
        tree: Arc<CgroupTree>,
    ) -> (Home, RunEngine) {
        let home = Home::new(&abs(home_dir));
        let store = Arc::new(StateStore::open(home.clone()).await.expect("open store"));
        let config = Config::from_toml_str(&format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n\
             [binaries]\nclaude = \"{cli_bin}\"\n[sandbox]\nmode = \"off\"\n\
             [limits]\nrun_memory_max_mib = {}\nrun_cpu_percent = {}\nrun_tasks_max = {}\n",
            limits.memory_max_mib, limits.cpu_percent, limits.tasks_max
        ))
        .expect("config");
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .expect("prompts");
        let engine = RunEngine::new(EngineParts {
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
        })
        .with_cgroup_tree(tree);
        (home, engine)
    }

    fn make_job(task: &str, run: &str, worktree: &Path) -> RunJob {
        RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: TaskId::from_str(task).expect("task"),
            run: RunId::from_str(run).expect("run"),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New {
                session_id: SessionId::from_str("0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07").expect("sess"),
            },
            prompt: "hello".to_owned(),
            working_dir: abs(worktree),
            identity: CommitIdentity::new("Agent".to_owned(), "agent@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        }
    }

    #[test]
    fn home_task_run_limit_hit_file_is_under_task_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = Home::new(&abs(dir.path()));
        let task = TaskId::from_str("task-20261218-100000-lh01").expect("task");
        assert_eq!(
            home.task_run_limit_hit_file(&task),
            dir.path().join("tasks").join(task.as_str()).join("run-limit-hit")
        );
    }

    #[tokio::test]
    async fn run_engine_records_memory_limit_hit_when_signaled_with_oom_kill() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("home");
        let worktree = dir.path().join("wt");
        let cg_base = dir.path().join("cg");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&worktree).expect("mkdir worktree");
        install_fake_agent_wrapper(&bin_dir, 1, 0);
        let cli = install_script_cli(dir.path(), "oom-cli.sh", "kill -9 $$");

        let limits = RunLimits {
            memory_max_mib: 64,
            cpu_percent: 0,
            tasks_max: 0,
        };
        let tree = make_fake_cgroup_tree(&cg_base, limits);
        let (home, engine) = build_engine(&home_dir, &bin_dir, cli.to_str().expect("utf8"), limits, tree).await;

        let job = make_job("task-20261218-100000-lh02", "run-20261218-100000-lh02", &worktree);
        let task = job.task.clone();
        let verdict = engine.run(job, &CancellationToken::new()).await.expect("run verdict");
        assert!(matches!(verdict, RunVerdict::Finished(_)));

        assert_eq!(
            engine.take_run_limit_hit(&task),
            Some(RunLimitHit::Memory { limit_mib: 64 })
        );
        assert_eq!(engine.take_run_limit_hit(&task), None, "take clears the stored hit");
        let marker = fs::read_to_string(home.task_run_limit_hit_file(&task)).expect("read run-limit-hit");
        assert_eq!(marker.trim(), "the run went over its memory limit of 64 MiB");
    }

    #[tokio::test]
    async fn run_engine_records_pids_limit_hit_on_clean_exit_and_clears_on_next_normal_run() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("home");
        let worktree = dir.path().join("wt");
        let cg_base = dir.path().join("cg");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&worktree).expect("mkdir worktree");
        install_fake_agent_wrapper(&bin_dir, 0, 2);
        let cli = install_script_cli(
            dir.path(),
            "done-cli.sh",
            r#"printf '{"type":"result","subtype":"success","result":"STATUS: DONE"}\n'"#,
        );

        let limits = RunLimits {
            memory_max_mib: 0,
            cpu_percent: 0,
            tasks_max: 32,
        };
        let tree = make_fake_cgroup_tree(&cg_base, limits);
        let (home, engine) = build_engine(&home_dir, &bin_dir, cli.to_str().expect("utf8"), limits, tree).await;

        let job1 = make_job("task-20261218-100000-lh03", "run-20261218-100000-lh03", &worktree);
        let task = job1.task.clone();
        let verdict1 = engine.run(job1, &CancellationToken::new()).await.expect("run 1");
        assert!(matches!(verdict1, RunVerdict::Finished(_)));
        assert_eq!(
            engine.take_run_limit_hit(&task),
            Some(RunLimitHit::Processes { limit_tasks: 32 })
        );
        let marker = fs::read_to_string(home.task_run_limit_hit_file(&task)).expect("read run-limit-hit");
        assert_eq!(marker.trim(), "the run reached its limit of 32 processes");

        // Second run with 0 events clears both the stored hit and the task's run-limit-hit file.
        install_fake_agent_wrapper(&bin_dir, 0, 0);
        let job2 = make_job("task-20261218-100000-lh03", "run-20261218-100001-lh04", &worktree);
        let verdict2 = engine.run(job2, &CancellationToken::new()).await.expect("run 2");
        assert!(matches!(verdict2, RunVerdict::Finished(_)));
        assert_eq!(engine.take_run_limit_hit(&task), None);
        assert!(
            !home.task_run_limit_hit_file(&task).exists(),
            "normal run must clear stale run-limit-hit marker"
        );
    }

    #[tokio::test]
    async fn run_engine_clears_stale_limit_hit_marker_before_run_and_on_interrupted_run() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("home");
        let worktree = dir.path().join("wt");
        let cg_base = dir.path().join("cg");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&worktree).expect("mkdir worktree");
        install_fake_agent_wrapper(&bin_dir, 0, 1);

        let limits = RunLimits {
            memory_max_mib: 0,
            cpu_percent: 0,
            tasks_max: 32,
        };
        let tree = make_fake_cgroup_tree(&cg_base, limits);

        // First run records a process limit hit on disk and in memory.
        let cli = install_script_cli(
            dir.path(),
            "run-cli.sh",
            r#"printf '{"type":"result","subtype":"success","result":"STATUS: DONE"}\n'"#,
        );
        let (home, engine) = build_engine(&home_dir, &bin_dir, cli.to_str().expect("utf8"), limits, tree).await;
        let job1 = make_job("task-20261218-100000-lh05", "run-20261218-100000-lh05", &worktree);
        let task = job1.task.clone();
        let verdict1 = engine.run(job1, &CancellationToken::new()).await.expect("run 1");
        assert!(matches!(verdict1, RunVerdict::Finished(_)));
        let marker_path = home.task_run_limit_hit_file(&task);
        assert!(marker_path.exists(), "first run must write run-limit-hit marker");

        // Second run: fake CLI checks that the stale marker was cleared before/while running, then waits until cancelled.
        let active_check = dir.path().join("marker-absent-while-active");
        drop(install_script_cli(
            dir.path(),
            "run-cli.sh",
            &format!(
                "if [ ! -e '{}' ]; then : > '{}'; fi\nexec sleep 30",
                marker_path.display(),
                active_check.display()
            ),
        ));
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let active_check_wait = active_check.clone();
        let canceller = tokio::spawn(async move {
            for _ in 0..200 {
                if active_check_wait.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            cancel_clone.cancel();
        });
        let job2 = make_job("task-20261218-100000-lh05", "run-20261218-100001-lh06", &worktree);
        let verdict2 = engine.run(job2, &cancel).await.expect("interrupted run");
        canceller.await.expect("join canceller");

        assert!(matches!(verdict2, RunVerdict::Interrupted { .. }));
        assert!(
            active_check.exists(),
            "stale run-limit-hit marker must be cleared before the next run executes"
        );
        assert_eq!(engine.take_run_limit_hit(&task), None);
        assert!(
            !marker_path.exists(),
            "interrupted run must not leave stale run-limit-hit marker"
        );
    }

    #[tokio::test]
    async fn run_engine_clears_stale_limit_hit_marker_when_create_run_cgroup_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("home");
        let worktree = dir.path().join("wt");
        let cg_base = dir.path().join("cg");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&worktree).expect("mkdir worktree");
        install_fake_agent_wrapper(&bin_dir, 0, 1);
        let cli = install_script_cli(
            dir.path(),
            "done-cli.sh",
            r#"printf '{"type":"result","subtype":"success","result":"STATUS: DONE"}\n'"#,
        );

        let limits = RunLimits {
            memory_max_mib: 0,
            cpu_percent: 0,
            tasks_max: 32,
        };
        let tree = make_fake_cgroup_tree(&cg_base, limits);
        let (home, engine) = build_engine(&home_dir, &bin_dir, cli.to_str().expect("utf8"), limits, tree).await;

        let job1 = make_job("task-20261218-100000-lh07", "run-20261218-100000-lh07", &worktree);
        let task = job1.task.clone();
        let verdict1 = engine.run(job1, &CancellationToken::new()).await.expect("run 1");
        assert!(matches!(verdict1, RunVerdict::Finished(_)));
        let marker_path = home.task_run_limit_hit_file(&task);
        assert!(marker_path.exists(), "first run must write run-limit-hit marker");

        // Break the fake cgroup `runs/` directory so `create_run_cgroup` fails with an error.
        fs::remove_dir_all(cg_base.join("runs")).expect("remove runs dir");
        let job2 = make_job("task-20261218-100000-lh07", "run-20261218-100001-lh08", &worktree);
        let result2 = engine.run(job2, &CancellationToken::new()).await;

        let err = result2.expect_err("removed runs dir must fail cgroup creation");
        assert!(
            matches!(&err, RunError::CgroupCreate { task: failed_task, .. } if *failed_task == task),
            "expected RunError::CgroupCreate for {task}; got {err:?}"
        );
        assert_eq!(engine.take_run_limit_hit(&task), None);
        assert!(
            !marker_path.exists(),
            "errored run must clear stale run-limit-hit marker"
        );
    }
}
