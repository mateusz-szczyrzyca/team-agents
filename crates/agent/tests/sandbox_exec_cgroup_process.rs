//! End-to-end process tests for `agent sandbox-exec --cgroup <dir>` (alone and combined with `--rules`) and real
//! cgroupfs integration when the host cgroup tree is writable.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use agent_core::cgroup::RunLimits;
use agent_core::ids::{RunId, TaskId};
use agent_runtime::cgroup::{RUN_OOM_SCORE_ADJ, SetupError, SetupOutcome, daemon_cgroup_base, setup_tree};
use agent_runtime::sandbox::{KernelSupport, SANDBOX_UNAVAILABLE_EXIT, probe_kernel};
use serde_json::json;

/// Kills and reaps a spawned helper child on drop so no orphan survives a test failure.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Best-effort cleanup of the helper process on test teardown.
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

/// Spawns `agent sandbox-exec --cgroup <cgroup_dir> -- /bin/sh -c "echo ready; read dummy"`,
/// waits until it prints `ready`, and returns the guarded child plus its open stdin pipe.
fn spawn_cgroup_waiter(cgroup_dir: &Path) -> io::Result<(ChildGuard, std::process::ChildStdin)> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("sandbox-exec")
        .arg("--cgroup")
        .arg(cgroup_dir)
        .arg("--")
        .arg("/bin/sh")
        .arg("-c")
        .arg("echo ready; read dummy")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("child stdout was not piped"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("child stdin was not piped"))?;
    let guard = ChildGuard(child);
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line)?;
    if line.trim() != "ready" {
        return Err(io::Error::other(format!("expected 'ready', got {line:?}")));
    }
    Ok((guard, stdin))
}

/// Sends a newline to a waiter spawned by [`spawn_cgroup_waiter`] so `read dummy` exits 0, and waits for it.
fn stop_cgroup_waiter(
    mut guard: ChildGuard,
    mut stdin: std::process::ChildStdin,
) -> io::Result<std::process::ExitStatus> {
    writeln!(stdin, "go")?;
    stdin.flush()?;
    drop(stdin);
    guard.0.wait()
}

/// Kills any leftover run cgroups and removes a temporary real sub-cgroup directory tree on drop.
struct TempSubCgroupGuard(PathBuf);

impl Drop for TempSubCgroupGuard {
    fn drop(&mut self) {
        // Best-effort cleanup of any run cgroups left behind on panic before removing the temporary sub-cgroup.
        let runs_dir = self.0.join("runs");
        if let Ok(entries) = fs::read_dir(&runs_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    drop(fs::write(path.join("cgroup.kill"), "1\n"));
                    drop(fs::remove_dir(&path));
                }
            }
        }
        drop(fs::remove_dir(&runs_dir));
        let daemon_dir = self.0.join("daemon");
        drop(fs::write(daemon_dir.join("cgroup.kill"), "1\n"));
        drop(fs::remove_dir(&daemon_dir));
        drop(fs::write(self.0.join("cgroup.kill"), "1\n"));
        drop(fs::remove_dir(&self.0));
    }
}

/// Writes `value` as JSON to `path`.
fn write_rules(path: &Path, value: &serde_json::Value) -> io::Result<()> {
    let text = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    fs::write(path, text)
}

/// Formats a path as UTF-8 for JSON rules in tests.
fn path_str(path: &Path) -> io::Result<String> {
    path.to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "non-utf8 temp path"))
}

/// Returns whether the host kernel supports Landlock filesystem write restrictions.
fn host_supports_fs_write() -> bool {
    match probe_kernel() {
        KernelSupport::UnsupportedOs | KernelSupport::NoLandlock => false,
        KernelSupport::Landlock(caps) => caps.fs_write,
    }
}

/// Runs `agent sandbox-exec` with optional `--cgroup` and `--rules` flags and returns captured output.
fn run_sandbox_exec(cgroup: Option<&Path>, rules: Option<&Path>, program: &str, args: &[&str]) -> io::Result<Output> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent"));
    cmd.arg("sandbox-exec");
    if let Some(dir) = cgroup {
        cmd.arg("--cgroup").arg(dir);
    }
    if let Some(file) = rules {
        cmd.arg("--rules").arg(file);
    }
    cmd.arg("--").arg(program).args(args);
    cmd.output()
}

#[test]
fn cgroup_only_writes_zero_to_procs_before_exec_with_no_status_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cgroup_dir = dir.path().join("run-cg");
    fs::create_dir(&cgroup_dir).expect("mkdir cgroup");
    let procs = cgroup_dir.join("cgroup.procs");
    fs::write(&procs, "").expect("create fake cgroup.procs");

    // The wrapped command reads cgroup.procs itself to prove the join happened BEFORE exec.
    let output = run_sandbox_exec(
        Some(&cgroup_dir),
        None,
        "/bin/sh",
        &["-c", &format!("cat '{}'", procs.display())],
    )
    .expect("run sandbox-exec --cgroup");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "expected exit 0, got {:?}, stderr:\n{stderr}",
        output.status
    );
    assert_eq!(stdout.trim(), "0", "cgroup.procs must contain 0 before exec");
    assert!(
        !stderr.contains("sandbox:"),
        "without --rules, no sandbox status line may be printed, got:\n{stderr}"
    );
}

#[test]
fn cgroup_only_raises_oom_score_adj_or_warns_visibly_on_stderr() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cgroup_dir = dir.path().join("run-cg");
    fs::create_dir(&cgroup_dir).expect("mkdir cgroup");
    fs::write(cgroup_dir.join("cgroup.procs"), "").expect("create fake cgroup.procs");

    let output = run_sandbox_exec(
        Some(&cgroup_dir),
        None,
        "/bin/sh",
        &["-c", "cat /proc/self/oom_score_adj"],
    )
    .expect("run sandbox-exec --cgroup");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "expected exit 0, got {:?}, stderr:\n{stderr}",
        output.status
    );
    let score: i32 = stdout.trim().parse().expect("parse child oom_score_adj");
    if score < RUN_OOM_SCORE_ADJ {
        assert!(
            stderr.contains("cgroup: cannot raise oom_score_adj:"),
            "failed oom_score_adj raise (score stayed {score}) must warn on stderr, got:\n{stderr}"
        );
    }
}

#[test]
fn cgroup_only_fails_with_exit_1_and_does_not_exec_when_procs_unwritable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("must-not-exist");

    // Case 1: cgroup directory lacks cgroup.procs (non-existent file cannot be opened for write without create).
    let missing_procs_dir = dir.path().join("missing-procs");
    fs::create_dir(&missing_procs_dir).expect("mkdir");
    let out_missing = run_sandbox_exec(
        Some(&missing_procs_dir),
        None,
        "/bin/sh",
        &["-c", &format!("touch '{}'", marker.display())],
    )
    .expect("run sandbox-exec on dir without cgroup.procs");

    assert_eq!(
        out_missing.status.code(),
        Some(1),
        "failed join must exit 1, stderr:\n{}",
        String::from_utf8_lossy(&out_missing.stderr)
    );
    assert!(
        !marker.exists(),
        "wrapped program must never run when cgroup join fails"
    );
    let stderr_missing = String::from_utf8_lossy(&out_missing.stderr);
    assert!(
        stderr_missing.contains("cgroup"),
        "stderr must report the cgroup join failure, got:\n{stderr_missing}"
    );

    // Case 2: cgroup.procs exists but is read-only.
    let readonly_dir = dir.path().join("readonly-procs");
    fs::create_dir(&readonly_dir).expect("mkdir");
    let procs = readonly_dir.join("cgroup.procs");
    fs::write(&procs, "").expect("create cgroup.procs");
    fs::set_permissions(&procs, fs::Permissions::from_mode(0o444)).expect("chmod 0444");

    let out_ro = run_sandbox_exec(
        Some(&readonly_dir),
        None,
        "/bin/sh",
        &["-c", &format!("touch '{}'", marker.display())],
    )
    .expect("run sandbox-exec on read-only cgroup.procs");

    // Restore permissions so tempdir cleanup always succeeds.
    fs::set_permissions(&procs, fs::Permissions::from_mode(0o644)).expect("restore chmod");

    assert_eq!(
        out_ro.status.code(),
        Some(1),
        "unwritable cgroup.procs must exit 1, stderr:\n{}",
        String::from_utf8_lossy(&out_ro.stderr)
    );
    assert!(
        !marker.exists(),
        "wrapped program must never run when cgroup.procs is unwritable"
    );
    let stderr_ro = String::from_utf8_lossy(&out_ro.stderr);
    assert!(
        stderr_ro.contains("cgroup"),
        "stderr must report the cgroup join failure, got:\n{stderr_ro}"
    );
}

#[test]
fn cgroup_with_rules_joins_first_then_applies_rules_and_prints_status_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cgroup_dir = dir.path().join("run-cg");
    let writable = dir.path().join("writable");
    fs::create_dir(&cgroup_dir).expect("mkdir cgroup");
    fs::create_dir(&writable).expect("mkdir writable");
    let procs = cgroup_dir.join("cgroup.procs");
    fs::write(&procs, "").expect("create fake cgroup.procs");

    // Note: cgroup_dir is intentionally NOT in `writable`. If Landlock were applied before the cgroup join,
    // writing to cgroup_dir/cgroup.procs would fail with EACCES.
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [path_str(&writable).expect("utf8")],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let blocked_file = cgroup_dir.join("after-rules");
    let allowed_file = writable.join("ok");
    let script = format!(
        "echo ok > '{}' && ! (echo bad > '{}' 2>/dev/null)",
        allowed_file.display(),
        blocked_file.display()
    );
    let output = run_sandbox_exec(Some(&cgroup_dir), Some(&rules), "/bin/sh", &["-c", &script])
        .expect("run sandbox-exec --cgroup --rules");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let procs_text = fs::read_to_string(&procs).expect("read cgroup.procs");
    assert_eq!(
        procs_text.trim(),
        "0",
        "cgroup join must happen before applying rules; stderr:\n{stderr}"
    );

    if host_supports_fs_write() {
        assert!(
            output.status.success(),
            "expected exit 0 with --cgroup and --rules, got {:?}, stderr:\n{stderr}",
            output.status
        );
        assert!(allowed_file.exists(), "writable path must remain writable");
        assert!(
            !blocked_file.exists(),
            "cgroup dir must be read-only once Landlock rules are applied"
        );
        assert!(
            stderr.contains("sandbox:"),
            "with --rules, sandbox status line must be printed, got:\n{stderr}"
        );
    } else {
        assert_eq!(
            output.status.code(),
            Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)),
            "host without Landlock must exit with SANDBOX_UNAVAILABLE_EXIT, stderr:\n{stderr}"
        );
    }
}

#[test]
fn rules_only_behaves_as_baseline_without_cgroup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writable = dir.path().join("writable");
    fs::create_dir(&writable).expect("mkdir writable");
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [path_str(&writable).expect("utf8")],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output =
        run_sandbox_exec(None, Some(&rules), "/bin/sh", &["-c", "echo baseline"]).expect("run sandbox-exec --rules");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    if host_supports_fs_write() {
        assert!(
            output.status.success(),
            "expected exit 0 for --rules alone, stderr:\n{stderr}"
        );
        assert_eq!(stdout.trim(), "baseline");
        assert!(
            stderr.contains("sandbox:"),
            "expected sandbox status line, got:\n{stderr}"
        );
    } else {
        assert_eq!(
            output.status.code(),
            Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)),
            "expected SANDBOX_UNAVAILABLE_EXIT, stderr:\n{stderr}"
        );
    }
}

#[test]
fn real_cgroupfs_runs_child_in_pids_limited_cgroup_or_reports_not_applied() {
    let limits = RunLimits {
        memory_max_mib: 0,
        cpu_percent: 0,
        tasks_max: 32,
    };
    let Ok(base) = daemon_cgroup_base() else {
        // Host has no unified cgroup v2 hierarchy; setup_tree on /sys/fs/cgroup reports Read failure.
        let outcome = setup_tree(Path::new("/sys/fs/cgroup"), std::process::id(), limits);
        assert!(
            matches!(outcome, SetupOutcome::NotApplied(SetupError::Read { .. })),
            "expected NotApplied(Read) without cgroup v2, got {outcome:?}"
        );
        return;
    };

    // Try creating a temporary sub-cgroup of our own under the current cgroup so we never touch sibling processes.
    let sub_name = format!("agent-test-{}", std::process::id());
    let sub_dir = base.join(&sub_name);
    if fs::create_dir(&sub_dir).is_err() {
        // Real cgroupfs is not writable here (e.g. read-only mount or Landlock); assert a typed environmental reason.
        let outcome = setup_tree(&base, std::process::id(), limits);
        assert!(
            matches!(
                outcome,
                SetupOutcome::NotApplied(
                    SetupError::Shared { .. }
                        | SetupError::MissingControllers { .. }
                        | SetupError::CreateDir { .. }
                        | SetupError::Read { .. }
                        | SetupError::Write { .. }
                )
            ),
            "expected typed environmental NotApplied on non-writable cgroupfs, got {outcome:?}"
        );
        return;
    }
    let _guard = TempSubCgroupGuard(sub_dir.clone());

    // Check whether `pids` is actually delegated to `sub_dir` before calling setup_tree.
    let controllers = fs::read_to_string(sub_dir.join("cgroup.controllers")).expect("read sub_dir controllers");
    let pids_available = controllers.split_ascii_whitespace().any(|c| c == "pids");

    // Place an isolated helper process inside `sub_dir` so `setup_tree` exercises real PID migration into `daemon/`.
    let (helper_guard, helper_stdin) = spawn_cgroup_waiter(&sub_dir).expect("spawn isolated helper in sub_dir");
    let helper_pid = helper_guard.0.id();

    let outcome = setup_tree(&sub_dir, helper_pid, limits);
    if !pids_available {
        assert!(
            matches!(
                outcome,
                SetupOutcome::NotApplied(SetupError::MissingControllers { ref names }) if names == "pids"
            ),
            "when pids is not delegated to sub_dir, setup must report MissingControllers(pids), got {outcome:?}"
        );
        let status = stop_cgroup_waiter(helper_guard, helper_stdin).expect("wait for helper");
        assert!(status.success(), "helper must exit 0, got {status:?}");
        return;
    }

    let SetupOutcome::Applied(tree) = outcome else {
        panic!("writable delegated cgroupfs with pids controller must apply, got {outcome:?}");
    };
    let helper_cgroup = fs::read_to_string(format!("/proc/{helper_pid}/cgroup")).expect("read helper /proc/cgroup");
    let expected_daemon_suffix = format!("{sub_name}/daemon");
    assert!(
        helper_cgroup.contains(&expected_daemon_suffix),
        "setup_tree must migrate helper PID {helper_pid} into {expected_daemon_suffix:?}, got {helper_cgroup:?}"
    );
    let task: TaskId = "task-20261218-195314-cg01".parse().expect("valid task id");
    let run: RunId = "run-20261218-195314-cg01".parse().expect("valid run id");
    let run_cg = tree.create_run(&task, &run).expect("create real run cgroup");
    let run_path = run_cg.path().to_path_buf();

    let (child_guard, child_stdin) =
        spawn_cgroup_waiter(&run_path).expect("spawn sandbox-exec --cgroup in real cgroup");
    let child_pid = child_guard.0.id();
    let proc_cgroup = fs::read_to_string(format!("/proc/{child_pid}/cgroup")).expect("read /proc/<pid>/cgroup");
    let run_dir_name = run_path.file_name().expect("run dir name").to_string_lossy();
    assert!(
        proc_cgroup.contains(run_dir_name.as_ref()),
        "child /proc/{child_pid}/cgroup ({proc_cgroup:?}) must contain {run_dir_name:?}"
    );

    let status = stop_cgroup_waiter(child_guard, child_stdin).expect("wait for child");
    assert!(status.success(), "child must exit 0, got {status:?}");

    let _events = run_cg.finish().expect("finish real run cgroup");
    assert!(!run_path.exists(), "finish must remove the real run cgroup directory");

    let helper_status = stop_cgroup_waiter(helper_guard, helper_stdin).expect("wait for helper");
    assert!(helper_status.success(), "helper must exit 0, got {helper_status:?}");
}
