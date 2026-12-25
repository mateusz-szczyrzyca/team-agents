//! End-to-end process tests for the executable allowlist in `agent sandbox-exec --rules <file> -- <program> <args>`.
//!
//! Tests the executable allowlist feature introduced in sandbox-rules.json version 2.
//! Runs the real `agent` binary in temporary directories without root. On kernels that lack a Landlock level or scope,
//! each test asserts the documented refusal or reduced-protection status line based on `probe_kernel()`, never skipping
//! silently.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};

use agent_runtime::sandbox::{KernelSupport, SANDBOX_UNAVAILABLE_EXIT, probe_kernel};
use serde_json::json;

/// Kills and reaps a sibling helper process when dropped so no orphan survives a test failure.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Best-effort cleanup of the helper sleep process on test teardown.
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

/// Writes `value` as JSON to `path`.
fn write_rules(path: &Path, value: &serde_json::Value) -> io::Result<()> {
    let text = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    fs::write(path, text)
}

/// Runs `agent sandbox-exec --rules <rules> -- <program> <args...>` and returns its captured output.
fn run_sandbox_exec(rules: &Path, program: &str, args: &[&str], extra_env: Option<(&str, &str)>) -> io::Result<Output> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent"));
    cmd.arg("sandbox-exec")
        .arg("--rules")
        .arg(rules)
        .arg("--")
        .arg(program)
        .args(args);
    if let Some((key, val)) = extra_env {
        cmd.env(key, val);
    }
    cmd.output()
}

/// Existing system paths required for `/bin/sh` and `/usr/bin/python3` to execute in `full` mode.
fn system_readable_paths() -> Vec<String> {
    ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/dev/null"]
        .into_iter()
        .filter(|p| Path::new(p).exists())
        .map(ToOwned::to_owned)
        .collect()
}

/// Returns whether the host supports Landlock writes (ABI v3+), reads, signals, and `unix_paths`.
fn host_flags() -> (bool, bool, bool, bool) {
    match probe_kernel() {
        KernelSupport::UnsupportedOs | KernelSupport::NoLandlock => (false, false, false, false),
        KernelSupport::Landlock(caps) => (caps.fs_write, caps.fs_read, caps.scopes.signals, caps.scopes.unix_paths),
    }
}

/// Formats a path as UTF-8 for JSON rules in tests.
fn path_str(path: &Path) -> io::Result<String> {
    path.to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "non-utf8 temp path"))
}

#[test]
fn a_version_1_rules_file_applies_as_before() {
    // Test that version 1 rules still work as before (no executable list)
    let dir = tempfile::tempdir().expect("tempdir");
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output = run_sandbox_exec(
        &rules,
        "/bin/sh",
        &["-c", "/bin/true"],
        None,
    )
    .expect("run sandbox-exec");

    // Should succeed since /bin/sh and /bin/true are in the default readable paths for full mode
    // or because we're in writes mode with no restrictions
    let (fs_write, fs_read, _, _) = host_flags();
    if fs_write && fs_read {
        assert!(output.status.success(), "expected success in full mode, stderr: {}", String::from_utf8_lossy(&output.stderr));
    } else if fs_write {
        // In writes mode, should still succeed for basic commands
        assert!(output.status.success(), "expected success in writes mode, stderr: {}", String::from_utf8_lossy(&output.stderr));
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(String::from_utf8_lossy(&output.stderr).contains("sandbox = \"off\""));
    }
}

#[test]
fn a_listed_program_runs() {
    // Test that a program listed in the executable allowlist runs successfully
    let dir = tempfile::tempdir().expect("tempdir");
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 2,
            "executable": ["/bin/true"],
            "writable": [],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output = run_sandbox_exec(
        &rules,
        "/bin/true",
        &[],
        None,
    )
    .expect("run sandbox-exec");

    let (fs_write, fs_read, _, _) = host_flags();
    if fs_write && fs_read {
        assert!(output.status.success(), "listed program should run in full mode, stderr: {}", String::from_utf8_lossy(&output.stderr));
    } else if fs_write {
        assert!(output.status.success(), "listed program should run in writes mode, stderr: {}", String::from_utf8_lossy(&output.stderr));
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(String::from_utf8_lossy(&output.stderr).contains("sandbox = \"off\""));
    }
}

#[test]
fn an_unlisted_program_is_refused() {
    // Test that a program NOT listed in the executable allowlist is refused
    let dir = tempfile::tempdir().expect("tempdir");
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 2,
            "executable": ["/bin/false"],  // /bin/true is not listed
            "writable": [],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output = run_sandbox_exec(
        &rules,
        "/bin/true",  // Not in the executable list
        &[],
        None,
    )
    .expect("run sandbox-exec");

    // Should be refused (exit code 1 for sandbox exec error)
    assert_eq!(output.status.code(), Some(1), "unlisted program should be refused, stdout: {}, stderr: {}", 
               String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    
    // Should show sandbox status line indicating the refusal
    let stderr = String::from_utf8_lossy(&output.stderr);
    let (fs_write, fs_read, _, _) = host_flags();
    if fs_write && fs_read {
        // Should show sandbox enforcement
        assert!(stderr.contains("sandbox: "), "stderr should show sandbox status line: {}", stderr);
    } else {
        // If sandbox unavailable, should show the off message
        assert!(stderr.contains("sandbox = \"off\""), "stderr should show sandbox off when unavailable: {}", stderr);
    }
}

#[test]
fn a_program_started_by_an_allowed_shell_is_refused() {
    // Test that even when using an allowed shell to start a program, if the program isn't listed, it's refused
    let dir = tempfile::tempdir().expect("tempdir");
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 2,
            "executable": ["/bin/sh"],  // Only shell is allowed
            "writable": [],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output = run_sandbox_exec(
        &rules,
        "/bin/sh",
        &["-c", "/bin/true"],  // Trying to run /bin/true through shell
        None,
    )
    .expect("run sandbox-exec");

    // Should be refused with exit code 126 (permission denied) when the executable allowlist blocks it
    let (fs_write, fs_read, _, _) = host_flags();
    if fs_write && fs_read {
        assert_eq!(output.status.code(), Some(126), "program started by allowed shell but not in executable list should be refused with 126, stderr: {}", 
                   String::from_utf8_lossy(&output.stderr));
        // Should show sandbox status line
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("sandbox: "), "stderr should show sandbox status line: {}", stderr);
    } else if fs_write {
        assert_eq!(output.status.code(), Some(126), "program started by allowed shell but not in executable list should be refused with 126 in writes mode, stderr: {}", 
                   String::from_utf8_lossy(&output.stderr));
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(String::from_utf8_lossy(&output.stderr).contains("sandbox = \"off\""));
    }
}

#[test]
fn a_writable_folder_is_not_executable_with_a_list() {
    // Test that copying a binary to a writable folder doesn't make it executable if not in the list
    let dir = tempfile::tempdir().expect("tempdir");
    let writable_dir = dir.path().join("writable");
    fs::create_dir_all(&writable_dir).expect("create writable dir");
    
    // Copy /bin/true to our writable directory
    let copied_true = writable_dir.join("true_copy");
    fs::copy("/bin/true", &copied_true).expect("copy /bin/true");
    fs::set_permissions(&copied_true, fs::Permissions::from_mode(0o755)).expect("make copied binary executable");

    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 2,
            "executable": ["/bin/sh"],  // Only shell is allowed, not our copied binary
            "writable": [path_str(&writable_dir).expect("writable dir path")],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output = run_sandbox_exec(
        &rules,
        &path_str(&copied_true).expect("copied true path"),
        &[],
        None,
    )
    .expect("run sandbox-exec");

    // Should be refused even though it's in a writable directory, because it's not in the executable list
    let (fs_write, fs_read, _, _) = host_flags();
    if fs_write && fs_read {
        assert_eq!(output.status.code(), Some(126), "copied binary in writable dir but not in executable list should be refused with 126, stderr: {}", 
                   String::from_utf8_lossy(&output.stderr));
        // Should show sandbox status line
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("sandbox: "), "stderr should show sandbox status line: {}", stderr);
    } else if fs_write {
        assert_eq!(output.status.code(), Some(126), "copied binary in writable dir but not in executable list should be refused with 126 in writes mode, stderr: {}", 
                   String::from_utf8_lossy(&output.stderr));
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(String::from_utf8_lossy(&output.stderr).contains("sandbox = \"off\""));
    }
}

#[test]
fn a_missing_listed_file_refuses_the_rules() {
    // Test that listing a non-existent file causes the rules to be rejected
    let dir = tempfile::tempdir().expect("tempdir");
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 2,
            "executable": ["/bin/true", "/this/path/does/not/exist"],  // Missing file
            "writable": [],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output = run_sandbox_exec(
        &rules,
        "/bin/sh",
        &["-c", "/bin/true"],
        None,
    )
    .expect("run sandbox-exec");

    // Should fail due to invalid rules (missing file in executable list)
    assert_eq!(output.status.code(), Some(1), "missing file in executable list should cause rules refusal, stdout: {}, stderr: {}", 
               String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    
    // stderr should name the missing path
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("/this/path/does/not/exist"), "stderr should name the missing path: {}", stderr);
    // Should not show sandbox success (since rules are invalid)
    assert!(!stderr.contains("sandbox: full") && !stderr.contains("sandbox: writes"), 
            "stderr should not show sandbox success when rules are invalid: {}", stderr);
}

#[test]
fn empty_list_denies_execution() {
    // Test that an empty executable list denies execution of any program
    let dir = tempfile::tempdir().expect("tempdir");
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 2,
            "executable": [],  // Empty list
            "writable": [],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output = run_sandbox_exec(
        &rules,
        "/bin/true",
        &[],
        None,
    )
    .expect("run sandbox-exec");

    // Should be refused since nothing is allowed to execute
    let (fs_write, fs_read, _, _) = host_flags();
    if fs_write && fs_read {
        assert_eq!(output.status.code(), Some(126), "empty executable list should refuse execution with 126, stderr: {}", 
                   String::from_utf8_lossy(&output.stderr));
        // Should show sandbox status line
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("sandbox: "), "stderr should show sandbox status line: {}", stderr);
    } else if fs_write {
        assert_eq!(output.status.code(), Some(126), "empty executable list should refuse execution with 126 in writes mode, stderr: {}", 
                   String::from_utf8_lossy(&output.stderr));
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(String::from_utf8_lossy(&output.stderr).contains("sandbox = \"off\""));
    }
}

#[test]
fn listed_directory_refusal() {
    // Test that listing a directory in the executable list causes refusal (directories aren't executable)
    let dir = tempfile::tempdir().expect("tempdir");
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 2,
            "executable": ["/bin"],  // Directory, not executable file
            "writable": [],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output = run_sandbox_exec(
        &rules,
        "/bin/sh",
        &["-c", "/bin/true"],
        None,
    )
    .expect("run sandbox-exec");

    // Should fail due to invalid rules (directory in executable list)
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("/bin"), "stderr should name the listed directory: {}", stderr);
    // Should not show sandbox success (since rules are invalid)
    assert!(!stderr.contains("sandbox: full") && !stderr.contains("sandbox: writes"), 
            "stderr should not show sandbox success when rules are invalid: {}", stderr);
    
    // Should fail with rules error (exit code 1)
    assert_eq!(output.status.code(), Some(1), "listing directory in executable list should cause rules refusal, stderr: {}", stderr);
}