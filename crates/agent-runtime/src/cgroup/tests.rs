//! Fake-tree unit tests for runtime cgroup v2 setup, per-run creation, teardown, and self-join.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::cgroup::RunLimits;
use agent_core::ids::{RunId, TaskId};

use super::*;

/// Plain-filesystem fake [`CgroupFs`] for deterministic unit tests without test-only production paths.
struct FakeCgroupFs<F> {
    /// PIDs for which `write_pid` returns `ESRCH` (simulating a process that exited mid-move).
    esrch_pids: HashSet<u32>,
    /// Callback invoked on every `populated 1` poll.
    on_poll: F,
}

impl<F> FakeCgroupFs<F>
where
    F: FnMut(&Path, usize),
{
    /// Creates a fake cgroupfs with the given poll callback and no `ESRCH` PIDs.
    fn new(on_poll: F) -> Self {
        Self {
            esrch_pids: HashSet::new(),
            on_poll,
        }
    }

    /// Configures `pid` to fail `write_pid` with `ESRCH`.
    fn with_esrch(mut self, pid: u32) -> Self {
        self.esrch_pids.insert(pid);
        self
    }
}

impl<F> CgroupFs for FakeCgroupFs<F>
where
    F: FnMut(&Path, usize),
{
    fn create_cgroup_dir(&mut self, dir: &Path) -> io::Result<()> {
        match fs::create_dir(dir) {
            Ok(()) => {
                // Emulate kernfs automatically materializing `cgroup.procs` in a new cgroup directory.
                fs::write(dir.join("cgroup.procs"), "")?;
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn write_pid(&mut self, procs_path: &Path, pid: u32) -> io::Result<()> {
        if self.esrch_pids.contains(&pid) {
            return Err(io::Error::from_raw_os_error(rustix::io::Errno::SRCH.raw_os_error()));
        }
        let mut file = OpenOptions::new().append(true).open(procs_path)?;
        let line = format!("{pid}\n");
        file.write_all(line.as_bytes())?;
        file.flush()
    }

    fn remove_cgroup_dir(&mut self, dir: &Path) -> io::Result<()> {
        // On a plain filesystem, remove fake virtual files before rmdir; refuse if subdirectories remain.
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::DirectoryNotEmpty,
                    "fake cgroup still has child directories",
                ));
            }
            fs::remove_file(entry.path())?;
        }
        fs::remove_dir(dir)
    }

    fn on_poll(&mut self, dir: &Path, attempt: usize) {
        (self.on_poll)(dir, attempt);
    }
}

/// Creates a fake cgroup base directory with `cgroup.procs`, `cgroup.controllers`, and `cgroup.subtree_control`.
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
    let mut ops = FakeCgroupFs::new(|leftover_dir: &Path, _attempt: usize| {
        if leftover_dir == populated_leftover {
            let kill = fs::read_to_string(leftover_dir.join("cgroup.kill")).expect("read kill");
            assert_eq!(kill, "1\n");
            killed_seen = true;
            fs::write(leftover_dir.join("cgroup.events"), "populated 0\n").expect("flip populated");
        }
    });
    let outcome = setup_tree_with_fs(&base, 42, limits, 5, &mut ops);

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
    let mut ops = FakeCgroupFs::new(|_, _| {});
    let shared = setup_tree_with_fs(&shared_base, 42, limits, 1, &mut ops);
    match shared {
        SetupOutcome::NotApplied(err @ SetupError::Shared { other_count: 1 }) => {
            assert_eq!(err.to_string(), "the daemon shares its cgroup with 1 other processes");
        }
        other => panic!("expected Shared {{ other_count: 1 }}, got {other:?}"),
    }

    // Missing controller (`memory` absent).
    let missing_dir = tempfile::tempdir().expect("tempdir");
    let missing_base = missing_dir.path().join("missing");
    make_fake_base(&missing_base, "42\n", "cpu pids\n");
    let missing = setup_tree_with_fs(&missing_base, 42, limits, 1, &mut ops);
    assert!(
        matches!(
            missing,
            SetupOutcome::NotApplied(SetupError::MissingControllers { ref names }) if names == "memory"
        ),
        "expected MissingControllers naming memory, got {missing:?}"
    );

    // Read-only base directory: creating `daemon/` fails with PermissionDenied.
    let ro_dir = tempfile::tempdir().expect("tempdir");
    let ro_base = ro_dir.path().join("ro");
    make_fake_base(&ro_base, "42\n", "cpu memory pids\n");
    fs::set_permissions(&ro_base, fs::Permissions::from_mode(0o555)).expect("chmod ro");
    let ro = setup_tree_with_fs(&ro_base, 42, limits, 1, &mut ops);
    fs::set_permissions(&ro_base, fs::Permissions::from_mode(0o755)).expect("restore perms");
    assert!(
        matches!(
            ro,
            SetupOutcome::NotApplied(SetupError::CreateDir { ref path, ref source })
                if *path == ro_base.join("daemon") && source.kind() == io::ErrorKind::PermissionDenied
        ),
        "expected CreateDir PermissionDenied for daemon/, got {ro:?}"
    );
}

#[test]
fn setup_tree_waits_for_a_short_lived_process_before_it_calls_the_cgroup_shared() {
    let limits = RunLimits {
        memory_max_mib: 128,
        cpu_percent: 100,
        tasks_max: 32,
    };

    // A `podman exec` process (PID 999) is in the container's cgroup at the first read and gone at the next (#1277).
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("container");
    make_fake_base(&base, "1\n42\n999\n", "cpu memory pids\n");
    let procs = base.join("cgroup.procs");
    let mut polled = Vec::new();
    let mut ops = FakeCgroupFs::new(|dir: &Path, attempt| {
        polled.push((dir.to_path_buf(), attempt));
        fs::write(&procs, "1\n42\n").expect("the exec process leaves");
    });
    let outcome = setup_tree_with_fs(&base, 42, limits, 3, &mut ops);
    assert!(
        matches!(outcome, SetupOutcome::Applied(_)),
        "a process that leaves while the daemon polls must not cost the run limits, got {outcome:?}"
    );
    assert_eq!(
        polled,
        vec![(base.clone(), 1)],
        "one poll on the base, then the cgroup is the daemon's"
    );
    assert_eq!(
        fs::read_to_string(base.join("daemon").join("cgroup.procs")).expect("daemon procs"),
        "1\n42\n",
        "only the processes that stayed are moved"
    );

    // A process that stays through every poll still makes the cgroup shared, after exactly `max_polls` polls.
    let stay_dir = tempfile::tempdir().expect("tempdir");
    let stay_base = stay_dir.path().join("session");
    make_fake_base(&stay_base, "1\n42\n999\n", "cpu memory pids\n");
    let mut stay_polls = 0;
    let mut stay_ops = FakeCgroupFs::new(|_: &Path, _| stay_polls += 1);
    let stayed = setup_tree_with_fs(&stay_base, 42, limits, 3, &mut stay_ops);
    assert!(
        matches!(stayed, SetupOutcome::NotApplied(SetupError::Shared { other_count: 1 })),
        "expected Shared {{ other_count: 1 }}, got {stayed:?}"
    );
    assert_eq!(
        stay_polls, 3,
        "the shared cgroup is polled max_polls times before the refusal"
    );
    assert!(!stay_base.join("daemon").exists(), "a shared cgroup is left as it was");
}

#[test]
fn setup_tree_reports_move_pid_failure_and_ignores_esrch() {
    let limits = RunLimits {
        memory_max_mib: 64,
        cpu_percent: 0,
        tasks_max: 32,
    };

    // Unwritable `daemon/cgroup.procs` must fail setup with SetupError::MovePid.
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("cg-move-fail");
    make_fake_base(&base, "42\n", "memory pids\n");
    let daemon_dir = base.join("daemon");
    fs::create_dir(&daemon_dir).expect("mkdir daemon");
    let daemon_procs = daemon_dir.join("cgroup.procs");
    fs::write(&daemon_procs, "").expect("create daemon cgroup.procs");
    fs::set_permissions(&daemon_procs, fs::Permissions::from_mode(0o444)).expect("chmod 0444");

    let mut ops = FakeCgroupFs::new(|_, _| {});
    let outcome = setup_tree_with_fs(&base, 42, limits, 1, &mut ops);
    fs::set_permissions(&daemon_procs, fs::Permissions::from_mode(0o644)).expect("restore chmod");
    assert!(
        matches!(
            outcome,
            SetupOutcome::NotApplied(SetupError::MovePid { pid: 42, ref path, ref source })
                if *path == daemon_procs && source.kind() == io::ErrorKind::PermissionDenied
        ),
        "expected MovePid PermissionDenied for PID 42, got {outcome:?}"
    );

    // ESRCH for a vanished PID (PID 1) is tolerated while self PID 42 is moved.
    let esrch_base = dir.path().join("cg-esrch");
    make_fake_base(&esrch_base, "1\n42\n", "memory pids\n");
    let mut esrch_ops = FakeCgroupFs::new(|_, _| {}).with_esrch(1);
    let esrch_outcome = setup_tree_with_fs(&esrch_base, 42, limits, 1, &mut esrch_ops);
    assert!(
        matches!(esrch_outcome, SetupOutcome::Applied(_)),
        "ESRCH during PID move must be ignored, got {esrch_outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(esrch_base.join("daemon/cgroup.procs")).expect("read daemon procs"),
        "42\n"
    );
}

#[test]
fn setup_tree_returns_not_applied_when_stuck_leftover_cannot_be_removed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("cg-stuck");
    make_fake_base(&base, "42\n", "memory pids\n");
    let stuck = base.join("runs/task-20261218-000000-eeee-run-20261218-000000-ffff");
    fs::create_dir_all(&stuck).expect("mkdir stuck");
    fs::write(stuck.join("cgroup.events"), "populated 1\n").expect("write events");
    fs::write(stuck.join("cgroup.kill"), "").expect("write kill");

    let limits = RunLimits {
        memory_max_mib: 64,
        cpu_percent: 0,
        tasks_max: 32,
    };
    let mut ops = FakeCgroupFs::new(|_, _| {});
    let outcome = setup_tree_with_fs(&base, 42, limits, 0, &mut ops);
    assert!(
        matches!(
            outcome,
            SetupOutcome::NotApplied(SetupError::CleanupLeftover {
                ref path,
                source: FinishRunError::StillPopulated { attempts: 0, .. },
            }) if *path == stuck
        ),
        "expected CleanupLeftover(StillPopulated), got {outcome:?}"
    );
    assert!(stuck.exists(), "stuck leftover directory must remain when unremoved");
}

#[test]
fn real_cgroup_fs_write_pid_requires_existing_file_and_writes_complete_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing-procs");
    let err = RealCgroupFs
        .write_pid(&missing, 42)
        .expect_err("RealCgroupFs::write_pid must not create missing cgroup.procs");
    assert_eq!(err.kind(), io::ErrorKind::NotFound);

    let existing = dir.path().join("cgroup.procs");
    fs::write(&existing, "").expect("create procs");
    RealCgroupFs
        .write_pid(&existing, 42)
        .expect("write_pid to existing file");
    assert_eq!(fs::read_to_string(&existing).expect("read procs"), "42\n");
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
    let mut ops = FakeCgroupFs::new(|_, _| {});
    let SetupOutcome::Applied(tree) = setup_tree_with_fs(&base, 42, limits, 1, &mut ops) else {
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
    let mut setup_ops = FakeCgroupFs::new(|_, _| {});
    let SetupOutcome::Applied(tree) = setup_tree_with_fs(&base, 42, limits, 1, &mut setup_ops) else {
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
    let mut finish_ops = FakeCgroupFs::new(|_dir: &Path, attempt: usize| {
        polls += 1;
        let kill = fs::read_to_string(run_path.join("cgroup.kill")).expect("read kill");
        assert_eq!(kill, "1\n");
        if attempt == 2 {
            fs::write(run_path.join("cgroup.events"), "populated 0\n").expect("flip populated");
        }
    });
    let events = run_cg.finish_with_fs(&mut finish_ops, 5).expect("finish must succeed");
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

    let mut stuck_ops = FakeCgroupFs::new(|_, _| {});
    let err = stuck_cg
        .finish_with_fs(&mut stuck_ops, 3)
        .expect_err("stuck cgroup must error after bound");
    assert!(matches!(
        err,
        FinishRunError::StillPopulated { ref dir, attempts: 3 } if *dir == stuck_path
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

    let raised = join_self_with_oom_path(&cg, &oom).expect("join must succeed");
    assert!(matches!(raised, OomScoreAdjOutcome::Raised));
    assert_eq!(fs::read_to_string(cg.join("cgroup.procs")).expect("read procs"), "0\n");
    assert_eq!(fs::read_to_string(&oom).expect("read oom"), "500\n");

    // Does not lower an already higher oom_score_adj.
    fs::write(&oom, "700\n").expect("write higher oom");
    let kept = join_self_with_oom_path(&cg, &oom).expect("join with higher oom");
    assert!(matches!(kept, OomScoreAdjOutcome::AlreadyAtOrAbove(700)));
    assert_eq!(fs::read_to_string(&oom).expect("read higher oom"), "700\n");

    // Reports typed OomScoreAdjError when oom_score_adj is missing, invalid, or read-only.
    let missing_oom = dir.path().join("no-oom");
    let missing_res = join_self_with_oom_path(&cg, &missing_oom).expect("join succeeds with oom warning");
    assert!(matches!(
        missing_res,
        OomScoreAdjOutcome::Failed(OomScoreAdjError::Read { ref path, .. }) if *path == missing_oom
    ));

    let bad_oom = dir.path().join("bad-oom");
    fs::write(&bad_oom, "not-an-int\n").expect("write bad oom");
    let bad_res = join_self_with_oom_path(&cg, &bad_oom).expect("join succeeds with parse warning");
    assert!(matches!(
        bad_res,
        OomScoreAdjOutcome::Failed(OomScoreAdjError::Parse { ref value, .. }) if value == "not-an-int"
    ));

    let ro_oom = dir.path().join("ro-oom");
    fs::write(&ro_oom, "200\n").expect("write ro oom");
    fs::set_permissions(&ro_oom, fs::Permissions::from_mode(0o444)).expect("chmod 0444");
    let ro_res = join_self_with_oom_path(&cg, &ro_oom).expect("join succeeds with write warning");
    fs::set_permissions(&ro_oom, fs::Permissions::from_mode(0o644)).expect("restore chmod");
    assert!(matches!(
        ro_res,
        OomScoreAdjOutcome::Failed(OomScoreAdjError::Write { ref path, ref source })
            if *path == ro_oom && source.kind() == io::ErrorKind::PermissionDenied
    ));

    // Fails when cgroup.procs is missing or unwritable.
    let missing_cg = dir.path().join("missing");
    let err = join_self_with_oom_path(&missing_cg, &oom).expect_err("missing procs must fail");
    assert!(matches!(err, CgroupJoinError::WriteProcs { .. }));
}

#[test]
fn write_pid_line_sends_pid_and_newline_in_one_write_call() {
    /// Emulates Linux `cgroup_procs_write`: rejects any write whose trimmed payload is empty (`EINVAL`)
    /// and records every individual `write()` call.
    struct CgroupProcsWriteRecorder {
        writes: Vec<Vec<u8>>,
    }

    impl io::Write for CgroupProcsWriteRecorder {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let trimmed = std::str::from_utf8(buf).map_or("", str::trim);
            if trimmed.is_empty() {
                return Err(io::Error::from_raw_os_error(22));
            }
            self.writes.push(buf.to_vec());
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut recorder = CgroupProcsWriteRecorder { writes: Vec::new() };
    write_pid_line(&mut recorder, 4242).expect("single complete PID line must succeed");
    assert_eq!(recorder.writes, vec![b"4242\n".to_vec()]);
}

#[test]
fn setup_tree_for_containment_allows_empty_limits_and_creates_a_run_cgroup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("cg");
    make_fake_base(&base, "1\n42\n", "cpu memory pids\n");
    fs::create_dir_all(base.join("daemon")).expect("mkdir daemon");
    fs::write(base.join("daemon/cgroup.procs"), "").expect("create daemon procs");

    let outcome = setup_tree_for_containment(&base, 42, RunLimits::default());

    let SetupOutcome::Applied(tree) = outcome else {
        panic!("expected Applied with empty limits, got {outcome:?}");
    };
    assert_eq!(tree.limits(), RunLimits::default());
    assert_eq!(
        fs::read_to_string(base.join("cgroup.subtree_control")).expect("read subtree_control"),
        ""
    );
    let task = TaskId::from_str("task-20261218-195314-jzdj").expect("task id");
    let run = RunId::from_str("run-20261218-195314-aaaa").expect("run id");
    let run_cg = tree.create_run(&task, &run).expect("create run cgroup");
    assert_eq!(
        fs::read_dir(run_cg.path()).expect("read run cgroup").count(),
        0,
        "empty limits must not write limit files"
    );
}
