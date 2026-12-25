//! Isolated process checks for exact executable-file grants and legacy sandbox rules.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use agent_runtime::sandbox::{KernelSupport, SANDBOX_UNAVAILABLE_EXIT, SandboxMode, probe_kernel};
use serde_json::json;

/// ELF interpreter needed by the dynamically linked test programs on the supported Linux image.
const LOADER: &str = "/lib64/ld-linux-x86-64.so.2";

/// Writes legacy rules when the list is absent, otherwise version 2 rules.
fn write_rules(dir: &Path, mode: SandboxMode, executable: Option<&[&str]>) -> io::Result<PathBuf> {
    let readable = match mode {
        SandboxMode::Writes => serde_json::Value::Null,
        SandboxMode::Full => json!(["/usr", "/bin", "/lib", "/lib64", "/etc", "/dev/null"]),
    };
    let value = [
        ("version", json!(if executable.is_some() { 2 } else { 1 })),
        ("writable", json!([dir])),
        ("readable", readable),
        ("scopes", json!([])),
    ]
    .into_iter()
    .chain(executable.map(|programs| ("executable", json!(programs))))
    .map(|(key, value)| (key.to_owned(), value))
    .collect::<serde_json::Map<String, serde_json::Value>>();
    let rules = dir.join("sandbox-rules.json");
    fs::write(&rules, serde_json::to_vec(&value).map_err(io::Error::other)?)?;
    Ok(rules)
}

/// Executes only the hidden sandbox wrapper, never a model CLI.
fn run(rules: &Path, program: &str, args: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_agent"))
        .args(["sandbox-exec", "--rules"])
        .arg(rules)
        .arg("--")
        .arg(program)
        .args(args)
        .output()
}

/// Checks whether the kernel can enforce execution restrictions alongside writes.
fn execution_supported() -> bool {
    match probe_kernel() {
        KernelSupport::Landlock(caps) => caps.fs_write && caps.fs_read,
        KernelSupport::UnsupportedOs | KernelSupport::NoLandlock => false,
    }
}

/// Asserts a supported execution result or the documented unavailable refusal.
fn assert_execution(output: &Output, expected: i32) -> io::Result<()> {
    let stderr = std::str::from_utf8(&output.stderr).map_err(io::Error::other)?;
    if execution_supported() {
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
        assert!(stderr.contains("sandbox: "), "{stderr}");
    } else {
        assert_eq!(
            output.status.code(),
            Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)),
            "{output:?}"
        );
        assert!(stderr.contains("sandbox = \"off\""), "{stderr}");
    }
    Ok(())
}

#[test]
fn a_version_1_rules_file_applies_as_before() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let rules = write_rules(dir.path(), mode, None).expect("legacy rules");
        let output = run(&rules, "/bin/sh", &["-c", "/bin/true"]).expect("sandbox wrapper");
        let supported = match probe_kernel() {
            KernelSupport::Landlock(caps) => caps.fs_write && (mode == SandboxMode::Writes || caps.fs_read),
            KernelSupport::UnsupportedOs | KernelSupport::NoLandlock => false,
        };
        let expected = if supported {
            0
        } else {
            i32::from(SANDBOX_UNAVAILABLE_EXIT)
        };
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
    }
}

#[test]
fn a_listed_program_runs() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let rules = write_rules(dir.path(), mode, Some(&[LOADER, "/bin/true"])).expect("rules");
        let output = run(&rules, "/bin/true", &[]).expect("sandbox wrapper");
        assert_execution(&output, 0).expect("UTF-8 diagnostics");
    }
}

#[test]
fn an_unlisted_program_is_refused() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let rules = write_rules(dir.path(), mode, Some(&[LOADER, "/bin/sh"])).expect("rules");
        let output = run(&rules, "/bin/true", &[]).expect("sandbox wrapper");
        assert_execution(&output, 1).expect("UTF-8 diagnostics");
    }
}

#[test]
fn a_program_started_by_an_allowed_shell_is_refused() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let rules = write_rules(dir.path(), mode, Some(&[LOADER, "/bin/sh"])).expect("rules");
        let output = run(&rules, "/bin/sh", &["-c", "exec /bin/true"]).expect("sandbox wrapper");
        assert_execution(&output, 126).expect("UTF-8 diagnostics");
    }
}

#[test]
fn a_writable_folder_is_not_executable_with_a_list() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let copied = dir.path().join("zażółć");
        fs::copy("/bin/true", &copied).expect("copy executable with permissions");
        let copied = copied.to_str().expect("UTF-8 temporary path");
        let rules = write_rules(dir.path(), mode, Some(&[LOADER, "/bin/sh"])).expect("rules");
        let output = run(&rules, "/bin/sh", &["-c", "exec \"$1\"", "sh", copied]).expect("sandbox wrapper");
        assert_execution(&output, 126).expect("UTF-8 diagnostics");
    }
}

#[test]
fn a_missing_listed_file_refuses_the_rules() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let missing = dir.path().join("missing-program");
        let missing = missing.to_str().expect("UTF-8 temporary path");
        let rules = write_rules(dir.path(), mode, Some(&[LOADER, "/bin/true", missing])).expect("rules");
        let output = run(&rules, "/bin/true", &[]).expect("sandbox wrapper");
        let stderr = std::str::from_utf8(&output.stderr).expect("UTF-8 diagnostics");
        if execution_supported() {
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(stderr.contains(missing), "{stderr}");
            assert!(!stderr.contains("sandbox: "), "{stderr}");
        } else {
            assert_execution(&output, 1).expect("UTF-8 diagnostics");
        }
    }
}

#[test]
fn empty_list_denies_execution() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let rules = write_rules(dir.path(), mode, Some(&[])).expect("rules");
        let output = run(&rules, "/bin/true", &[]).expect("sandbox wrapper");
        assert_execution(&output, 1).expect("UTF-8 diagnostics");
    }
}

#[test]
fn listed_directory_refusal() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let dir = tempfile::tempdir().expect("temporary directory");
        let rules = write_rules(dir.path(), mode, Some(&[LOADER, "/bin"])).expect("rules");
        let output = run(&rules, "/bin/true", &[]).expect("sandbox wrapper");
        let stderr = std::str::from_utf8(&output.stderr).expect("UTF-8 diagnostics");
        if execution_supported() {
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(stderr.contains("/bin"), "{stderr}");
            assert!(!stderr.contains("sandbox: "), "{stderr}");
        } else {
            assert_execution(&output, 1).expect("UTF-8 diagnostics");
        }
    }
}
