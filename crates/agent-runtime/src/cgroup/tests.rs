//! Fake-tree unit tests for runtime cgroup v2 setup, per-run creation, teardown, and self-join.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::str::FromStr;

use agent_core::cgroup::RunLimits;
use agent_core::ids::{RunId, TaskId};

use super::*;

/// Creates a fake cgroup base directory with `cgroup.procs` and `cgroup.controllers`.
fn make_fake_base(base: &Path, procs: &str, controllers: &str) {
    fs::create_dir_all(base).expect("create fake base");
    fs::write(base.join("cgroup.procs"), procs).expect("write cgroup.procs");
    fs::write(base.join("cgroup.controllers"), controllers).expect("write cgroup.controllers");
    fs::write(base.join("cgroup.subtree_control"), "").expect("write cgroup.subtree_control");
}

#[test]
fn daemon_cgroup_base_from_joins_unified_path_under_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proc_root = dir.path().join("proc-root");
    fs::write(&proc_root, "0::/\n").expect("write root proc cgroup");
    assert_eq!(
        daemon_cgroup_base_from(&proc_root, Path::new("/sys/fs/cgroup")).expect("root base"),
        PathBuf::from("/sys/fs/cgroup")
    );

    let proc_nested = dir.path().join("proc-nested");
    fs::write(&proc_nested, "12:pids:/old\n0::/user.slice/agent.scope\n").expect("write nested proc cgroup");
    assert_eq!(
        daemon_cgroup_base_from(&proc_nested, Path::new("/sys/fs/cgroup")).expect("nested base"),
        PathBuf::from("/sys/fs/cgroup/user.slice/agent.scope")
    );
}

#[test]
fn setup_tree_moves_pids_enables_only_needed_controllers_and_cleans_leftovers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("cg");
    make_fake_base(&base, "1\n42\n", "cpuset cpu io memory pids\n");

    let runs = base.join("runs");
    let empty_leftover = runs.join("task-20261218-000000-aaaa-run-20261218-000000-bbbb");
    let populated_leftover = runs.join("task-20261218-000000-cccc-run-20261218-000000-dddd");
    fs::create_dir_all(&empty_leftover).expect("mkdir empty leftover");
    fs::write(empty_leftover.join("cgroup.events"), "populated 0\n").expect("write empty events");
    fs::create_dir_all(&populated_leftover).expect("mkdir populated leftover");
    fs::write(populated_leftover.join("cgroup.events"), "populated 1\n").expect("write populated events");
    fs::write(populated_leftover.join("cgroup.kill"), "").expect("write kill");

    let limits = RunLimits {
        memory_max_mib: 256,
        cpu_percent: 0,
        tasks_max: 64,
    };

    let mut killed_seen = false;
    let outcome = setup_tree_with_wait(&base, 42, limits, 5, |leftover_dir, _attempt| {
        if leftover_dir == populated_leftover {
            let kill = fs::read_to_string(leftover_dir.join("cgroup.kill")).expect("read kill");
            assert_eq!(kill, "1\n");
            killed_seen = true;
            fs::write(leftover_dir.join("cgroup.events"), "populated 0\n").expect("flip populated");
        }
    });

    let SetupOutcome::Applied(tree) = outcome else {
        panic!("expected Applied, got {outcome:?}");
    };
    assert_eq!(tree.base(), base.as_path());
    assert_eq!(tree.runs_dir(), runs.as_path());
    assert_eq!(tree.limits(), limits);

    let moved = fs::read_to_string(base.join("daemon/cgroup.procs")).expect("read daemon procs");
    assert_eq!(moved, "1\n42\n");
    assert_eq!(
        fs::read_to_string(base.join("cgroup.subtree_control")).expect("read base subtree_control"),
        "+memory +pids\n"
    );
    assert_eq!(
        fs::read_to_string(runs.join("cgroup.subtree_control")).expect("read runs subtree_control"),
        "+memory +pids\n"
    );
    assert!(killed_seen, "populated leftover must be killed before removal");
    assert!(!empty_leftover.exists(), "empty leftover must be removed");
    assert!(!populated_leftover.exists(), "populated leftover must be removed");
}

#[test]
fn setup_tree_returns_not_applied_for_read_only_missing_controller_and_shared_cgroup() {
    let limits = RunLimits {
        memory_max_mib: 128,
        cpu_percent: 100,
        tasks_max: 32,
    };

    // Shared cgroup (self + PID 1 + shell PID 999).
    let shared_dir = tempfile::tempdir().expect("tempdir");
    let shared_base = shared_dir.path().join("shared");
    make_fake_base(&shared_base, "1\n42\n999\n", "cpu memory pids\n");
    let shared = setup_tree_with_wait(&shared_base, 42, limits, 1, |_, _| {});
    assert_eq!(
        shared,
        SetupOutcome::NotApplied {
            reason: "the daemon shares its cgroup with 1 other processes".to_owned(),
        }
    );

    // Missing controller (`memory` absent).
    let missing_dir = tempfile::tempdir().expect("tempdir");
    let missing_base = missing_dir.path().join("missing");
    make_fake_base(&missing_base, "42\n", "cpu pids\n");
    let missing = setup_tree_with_wait(&missing_base, 42, limits, 1, |_, _| {});
    match missing {
        SetupOutcome::NotApplied { reason } => {
            assert!(reason.contains("memory"), "expected missing memory in reason: {reason}");
        }
        SetupOutcome::Applied(_) => panic!("missing controller must not apply"),
    }

    // Read-only base directory.
    let ro_dir = tempfile::tempdir().expect("tempdir");
    let ro_base = ro_dir.path().join("ro");
    make_fake_base(&ro_base, "42\n", "cpu memory pids\n");
    fs::set_permissions(&ro_base, fs::Permissions::from_mode(0o555)).expect("chmod ro");
    let ro = setup_tree_with_wait(&ro_base, 42, limits, 1, |_, _| {});
    fs::set_permissions(&ro_base, fs::Permissions::from_mode(0o755)).expect("restore perms");
    match ro {
        SetupOutcome::NotApplied { reason } => {
            assert!(!reason.is_empty(), "read-only base must explain failure");
            assert!(
                !reason.contains("stub"),
                "read-only base must return real OS reason, got: {reason}"
            );
        }
        SetupOutcome::Applied(_) => panic!("read-only base must not apply"),
    }
}

#[test]
fn create_run_writes_exact_limit_files_and_oom_group_when_memory_limited() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("cg");
    make_fake_base(&base, "42\n", "cpu memory pids\n");
    let limits = RunLimits {
        memory_max_mib: 64,
        cpu_percent: 50,
        tasks_max: 32,
    };
    let SetupOutcome::Applied(tree) = setup_tree_with_wait(&base, 42, limits, 1, |_, _| {}) else {
        panic!("setup must apply");
    };

    let task = TaskId::from_str("task-20261218-195314-jzdj").expect("task id");
    let run = RunId::from_str("run-20261218-195314-aaaa").expect("run id");
    let run_cg = tree.create_run(&task, &run).expect("create run cgroup");

    assert_eq!(
        run_cg.path(),
        base.join("runs/task-20261218-195314-jzdj-run-20261218-195314-aaaa")
    );
    assert_eq!(
        fs::read_to_string(run_cg.path().join("memory.max")).expect("memory.max"),
        "67108864\n"
    );
    assert_eq!(
        fs::read_to_string(run_cg.path().join("memory.swap.max")).expect("memory.swap.max"),
        "0\n"
    );
    assert_eq!(
        fs::read_to_string(run_cg.path().join("memory.oom.group")).expect("memory.oom.group"),
        "1\n"
    );
    assert_eq!(
        fs::read_to_string(run_cg.path().join("cpu.max")).expect("cpu.max"),
        "50000 100000\n"
    );
    assert_eq!(
        fs::read_to_string(run_cg.path().join("pids.max")).expect("pids.max"),
        "32\n"
    );
}

#[test]
fn finish_reads_counts_kills_waits_for_unpopulated_and_errors_past_bound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("cg");
    make_fake_base(&base, "42\n", "cpu memory pids\n");
    let limits = RunLimits {
        memory_max_mib: 64,
        cpu_percent: 0,
        tasks_max: 32,
    };
    let SetupOutcome::Applied(tree) = setup_tree_with_wait(&base, 42, limits, 1, |_, _| {}) else {
        panic!("setup must apply");
    };

    let task = TaskId::from_str("task-20261218-195314-jzdj").expect("task id");
    let run1 = RunId::from_str("run-20261218-195314-aaaa").expect("run1");
    let run_cg = tree.create_run(&task, &run1).expect("create run1");
    let run_path = run_cg.path().to_path_buf();
    fs::write(run_path.join("memory.events"), "low 0\noom_kill 2\n").expect("memory.events");
    fs::write(run_path.join("pids.events"), "max 4\n").expect("pids.events");
    fs::write(run_path.join("cgroup.events"), "populated 1\n").expect("cgroup.events");
    fs::write(run_path.join("cgroup.kill"), "").expect("cgroup.kill");

    let mut polls = 0usize;
    let events = run_cg
        .finish_with_wait(5, |attempt| {
            polls += 1;
            let kill = fs::read_to_string(run_path.join("cgroup.kill")).expect("read kill");
            assert_eq!(kill, "1\n");
            if attempt == 2 {
                fs::write(run_path.join("cgroup.events"), "populated 0\n").expect("flip populated");
            }
        })
        .expect("finish must succeed");
    assert_eq!(
        events,
        RunCgroupEvents {
            oom_kill: Some(2),
            pids_max: Some(4),
        }
    );
    assert_eq!(polls, 2);
    assert!(!run_path.exists(), "finished run cgroup must be removed");

    // Bound exceeded when `populated` never turns 0.
    let run2 = RunId::from_str("run-20261218-195314-bbbb").expect("run2");
    let stuck_cg = tree.create_run(&task, &run2).expect("create run2");
    let stuck_path = stuck_cg.path().to_path_buf();
    fs::write(stuck_path.join("cgroup.events"), "populated 1\n").expect("cgroup.events");
    fs::write(stuck_path.join("cgroup.kill"), "").expect("cgroup.kill");

    let err = stuck_cg
        .finish_with_wait(3, |_| {})
        .expect_err("stuck cgroup must error after bound");
    assert!(matches!(
        err,
        CgroupError::StillPopulated { ref dir, attempts: 3 } if *dir == stuck_path
    ));
}

#[test]
fn join_self_writes_zero_raises_oom_score_adj_and_fails_on_unwritable_procs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cg = dir.path().join("run");
    fs::create_dir_all(&cg).expect("mkdir cg");
    fs::write(cg.join("cgroup.procs"), "").expect("create cgroup.procs");
    let oom = dir.path().join("oom_score_adj");
    fs::write(&oom, "200\n").expect("write oom");

    join_self_with_oom_path(&cg, &oom).expect("join must succeed");
    assert_eq!(fs::read_to_string(cg.join("cgroup.procs")).expect("read procs"), "0\n");
    assert_eq!(fs::read_to_string(&oom).expect("read oom"), "500\n");

    // Does not lower an already higher oom_score_adj.
    fs::write(&oom, "700\n").expect("write higher oom");
    join_self_with_oom_path(&cg, &oom).expect("join with higher oom");
    assert_eq!(fs::read_to_string(&oom).expect("read higher oom"), "700\n");

    // Fails when cgroup.procs is missing or unwritable.
    let missing_cg = dir.path().join("missing");
    let err = join_self_with_oom_path(&missing_cg, &oom).expect_err("missing procs must fail");
    assert!(matches!(err, CgroupJoinError::WriteProcs { .. }));
}
