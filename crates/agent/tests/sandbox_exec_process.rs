//! End-to-end process tests for the hidden `agent sandbox-exec --rules <file> -- <program> <args>` subcommand.
//!
//! Runs the real `agent` binary in temporary directories without root. On kernels that lack a Landlock level or scope,
//! each test asserts the documented refusal or reduced-protection status line based on `probe_kernel()`, never skipping
//! silently.

use std::fs;
use std::io;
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
fn sandbox_exec_is_hidden_from_help() {
    let output = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("--help")
        .output()
        .expect("run agent --help");
    assert!(output.status.success(), "help must succeed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("sandbox-exec"),
        "sandbox-exec must be hidden from help:\n{stdout}"
    );
}

#[test]
fn refuses_invalid_rules_before_running_program() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("ran");
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": ["relative/path"],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output = run_sandbox_exec(
        &rules,
        "/bin/sh",
        &["-c", &format!("touch '{}'", marker.display())],
        None,
    )
    .expect("run sandbox-exec");

    assert!(!output.status.success(), "invalid rules must be refused");
    assert!(!marker.exists(), "wrapped program must never run on invalid rules");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("absolute"),
        "stderr must name the validation problem, got: {stderr}"
    );
}

#[test]
fn writes_mode_allows_writable_and_refuses_outside_and_grandchild() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writable = dir.path().join("writable");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&writable).expect("mkdir writable");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let writable_file = dir.path().join("single.txt");
    fs::write(&writable_file, "before").expect("write single.txt");
    let outside_file = outside.join("existing.txt");
    fs::write(&outside_file, "keep").expect("write existing.txt");
    let missing_optional = dir.path().join("optional-missing-dir");

    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [
                path_str(&writable).expect("utf8"),
                path_str(&writable_file).expect("utf8"),
                path_str(&missing_optional).expect("utf8"),
            ],
            "readable": null,
            "scopes": []
        }),
    )
    .expect("write rules");

    let script = r#"
import errno, os, subprocess, sys
w_dir, w_file, out_file = sys.argv[1], sys.argv[2], sys.argv[3]
with open(os.path.join(w_dir, "ok.txt"), "w") as f:
    f.write("inside")
with open(w_file, "w") as f:
    f.write("updated")
try:
    with open(out_file, "w") as f:
        f.write("bad")
    sys.exit(10)
except OSError as e:
    if e.errno != errno.EACCES:
        sys.exit(11)
grandchild = subprocess.run(
    ["/bin/sh", "-c", 'python3 -c \'import errno, sys\ntry:\n open(sys.argv[1], "w")\n sys.exit(20)\nexcept OSError as e:\n sys.exit(0 if e.errno == errno.EACCES else 21)\' "$1"', "_", out_file],
    check=False,
)
sys.exit(grandchild.returncode)
"#;

    let output = run_sandbox_exec(
        &rules,
        "/usr/bin/python3",
        &[
            "-c",
            script,
            &path_str(&writable).expect("utf8"),
            &path_str(&writable_file).expect("utf8"),
            &path_str(&outside_file).expect("utf8"),
        ],
        None,
    )
    .expect("run sandbox-exec");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let (fs_write, _, _, _) = host_flags();
    if fs_write {
        assert!(output.status.success(), "expected success, stderr: {stderr}");
        assert!(
            stderr.lines().any(|l| l == "sandbox: writes (files)"),
            "stderr: {stderr}"
        );
        assert_eq!(fs::read_to_string(writable.join("ok.txt")).expect("read ok"), "inside");
        assert_eq!(fs::read_to_string(&writable_file).expect("read single"), "updated");
        assert_eq!(fs::read_to_string(&outside_file).expect("read outside"), "keep");
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(stderr.contains("sandbox = \"off\""), "stderr: {stderr}");
        assert!(!writable.join("ok.txt").exists(), "program must not run");
    }
}

/// Verification probe: binds a nested daemon socket in its temporary directory, then attempts to create, overwrite
/// and delete files in another task's temporary directory.
const VERIFICATION_NESTED_DAEMON_SCRIPT: &str = r#"
import errno, os, socket, sys
temporary, victim = sys.argv[1], sys.argv[2]
nested = os.path.join(temporary, "tam", "task-nested")
os.makedirs(nested)
sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
sock.bind(os.path.join(nested, "bus.sock"))
sock.close()

def create():
    with open(os.path.join(victim, "new.txt"), "w") as handle:
        handle.write("bad")

def overwrite():
    with open(os.path.join(victim, "keep.txt"), "w") as handle:
        handle.write("bad")

def delete():
    os.unlink(os.path.join(victim, "remove.txt"))

for index, action in enumerate([create, overwrite, delete]):
    try:
        action()
    except OSError as error:
        if error.errno != errno.EACCES:
            sys.exit(20 + index)
    else:
        sys.exit(10 + index)
"#;

#[test]
fn verification_rules_allow_a_nested_daemon_and_refuse_another_tasks_temporary_files() {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    use std::str::FromStr as _;

    use agent_core::sandbox::{VerificationPlaces, verification_rules};

    let dir = tempfile::tempdir().expect("tempdir");
    let verify_dir = dir.path().join("verify");
    let temporary = dir.path().join("tmp");
    fs::create_dir_all(&verify_dir).expect("create verification directory");
    fs::create_dir_all(&temporary).expect("create verification temporary directory");
    let lock = dir.path().join("machine.lock");
    let lock_queue = dir.path().join("machine.lock.queue");
    let lock_progress = dir.path().join("machine.lock.progress");
    let abs = |path: &Path| {
        agent_core::config::AbsolutePath::from_str(path.to_str().expect("utf8 fixture path"))
            .expect("absolute fixture path")
    };
    let places = VerificationPlaces {
        directory: abs(&verify_dir),
        temporary: abs(&temporary),
        test_lock: [abs(&lock), abs(&lock_queue), abs(&lock_progress)],
        null_device: abs(Path::new("/dev/null")),
    };
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &serde_json::to_value(verification_rules(&places)).expect("encode verification rules"),
    )
    .expect("write verification rules");

    let root = agent_core::sandbox::cli_socket_root();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .expect("create private socket root");
    let victim = tempfile::Builder::new()
        .prefix("task-20261226-")
        .tempdir_in(&root)
        .expect("create another task's private directory");
    fs::set_permissions(victim.path(), fs::Permissions::from_mode(0o700))
        .expect("make another task's directory private");
    fs::write(victim.path().join("keep.txt"), "keep\n").expect("write victim keep file");
    fs::write(victim.path().join("remove.txt"), "remove\n").expect("write victim remove file");

    let output = run_sandbox_exec(
        &rules,
        "/usr/bin/python3",
        &[
            "-c",
            VERIFICATION_NESTED_DAEMON_SCRIPT,
            &path_str(&temporary).expect("utf8 temporary"),
            &path_str(victim.path()).expect("utf8 victim"),
        ],
        None,
    )
    .expect("run sandbox-exec");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let (fs_write, _, _, _) = host_flags();
    if fs_write {
        assert!(output.status.success(), "expected success, stderr: {stderr}");
        assert!(
            temporary.join("tam/task-nested/bus.sock").exists(),
            "nested daemon socket is created"
        );
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(stderr.contains("sandbox = \"off\""), "stderr: {stderr}");
        assert!(!temporary.join("tam").exists(), "program must not run");
    }
    assert_eq!(
        fs::read_to_string(victim.path().join("keep.txt")).expect("read victim keep file"),
        "keep\n"
    );
    assert_eq!(
        fs::read_to_string(victim.path().join("remove.txt")).expect("read victim remove file"),
        "remove\n"
    );
    assert!(
        !victim.path().join("new.txt").exists(),
        "victim file must not be created"
    );
}

#[test]
fn full_mode_allows_readable_and_refuses_outside_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writable = dir.path().join("writable");
    let readable = dir.path().join("readable");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&writable).expect("mkdir writable");
    fs::create_dir_all(&readable).expect("mkdir readable");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let ok_file = readable.join("ok.txt");
    let secret_file = outside.join("secret.txt");
    fs::write(&ok_file, "allowed").expect("write ok.txt");
    fs::write(&secret_file, "secret").expect("write secret.txt");

    let mut read_list = system_readable_paths();
    read_list.push(path_str(&readable).expect("utf8"));
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [path_str(&writable).expect("utf8")],
            "readable": read_list,
            "scopes": []
        }),
    )
    .expect("write rules");

    let write_file = writable.join("note.txt");
    let exec_file = writable.join("run.sh");

    let script = r##"
import errno, os, subprocess, sys
with open(sys.argv[1], "r") as f:
    assert f.read() == "allowed"
with open(sys.argv[3], "w") as f:
    f.write("written")
with open(sys.argv[3], "r") as f:
    assert f.read() == "written"
with open(sys.argv[4], "w") as f:
    f.write("#!/bin/sh\necho executed-from-writable\n")
os.chmod(sys.argv[4], 0o755)
out = subprocess.check_output([sys.argv[4]], text=True)
assert out.strip() == "executed-from-writable"
try:
    with open(sys.argv[2], "r") as f:
        f.read()
    sys.exit(10)
except OSError as e:
    sys.exit(0 if e.errno == errno.EACCES else 11)
"##;

    let output = run_sandbox_exec(
        &rules,
        "/usr/bin/python3",
        &[
            "-c",
            script,
            &path_str(&ok_file).expect("utf8"),
            &path_str(&secret_file).expect("utf8"),
            &path_str(&write_file).expect("utf8"),
            &path_str(&exec_file).expect("utf8"),
        ],
        None,
    )
    .expect("run sandbox-exec");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let (fs_write, fs_read, _, _) = host_flags();
    if fs_write && fs_read {
        assert!(output.status.success(), "expected success, stderr: {stderr}");
        assert!(stderr.lines().any(|l| l == "sandbox: full (files)"), "stderr: {stderr}");
        assert_eq!(fs::read_to_string(&write_file).expect("read written"), "written");
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(stderr.contains("sandbox = \"off\""), "stderr: {stderr}");
    }
}

// R9: Landlock binds a file rule to the inode it was applied to. The full sandbox grants the run-config directory, so
// replacing run-config/agents.toml with a rename (a new inode) after the sandbox started keeps it readable. A run
// outlives an editor's atomic save of agents.toml because its in-run commands read this copy (#950).
#[test]
fn a_run_reads_the_copy_after_it_is_replaced() {
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::MetadataExt;
    use std::process::Stdio;
    use std::str::FromStr;

    use agent_core::config::{AbsolutePath, SandboxMode};
    use agent_core::kinds::CliKind;
    use agent_core::sandbox::{AgentSandboxConfig, RunEnvironment, TaskPlaces, sandbox_rules};

    let (fs_write, fs_read, _, _) = host_flags();
    if !(fs_write && fs_read) {
        return;
    }
    let abs = |path: &Path| AbsolutePath::from_str(path.to_str().expect("utf8 path")).expect("absolute path");
    let dir = tempfile::tempdir().expect("tempdir");
    let agents_home = dir.path().join("agents-home");
    let run_config = agents_home.join("run-config");
    let task_dir = dir.path().join("task");
    let user_home = dir.path().join("home");
    fs::create_dir_all(&run_config).expect("create run-config");
    fs::create_dir_all(&task_dir).expect("create task dir");
    fs::create_dir_all(&user_home).expect("create user home");
    let copy = run_config.join("agents.toml");
    fs::write(&copy, "before\n").expect("write old copy");
    let old_inode = fs::metadata(&copy).expect("metadata").ino();

    let rules = sandbox_rules(
        &TaskPlaces {
            worktree: None,
            task_dir: abs(&task_dir),
            git_common_dir: None,
            git_worktree_dir: None,
            repo_checkout: None,
            agent: None,
            bus_dir: abs(&dir.path().join("bus")),
            teammate_places: Vec::new(),
            teammate_entries: Vec::new(),
        },
        &AgentSandboxConfig {
            cli: CliKind::Codex,
            mode: SandboxMode::Full,
            extra_writable: Vec::new(),
            extra_readable: Vec::new(),
            account_env: BTreeMap::new(),
            signing_key: None,
        },
        &RunEnvironment {
            home: abs(&user_home),
            agents_home: abs(&agents_home),
            temp_dir: abs(dir.path()),
            path_dirs: Vec::new(),
            resolved_binaries: vec![abs(Path::new("/bin/sh"))],
        },
    )
    .expect("full mode yields rules");
    let rules_path = dir.path().join("sandbox-rules.json");
    fs::write(&rules_path, serde_json::to_string(&rules).expect("serialize rules")).expect("write rules");

    let script = r#"printf 'ready\n'; read -r _line; cat "$1""#;
    let mut child = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_agent"))
            .arg("sandbox-exec")
            .arg("--rules")
            .arg(&rules_path)
            .arg("--")
            .arg("/bin/sh")
            .arg("-c")
            .arg(script)
            .arg("sh")
            .arg(&copy)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start sandboxed process"),
    );
    let mut stdout = BufReader::new(child.0.stdout.take().expect("child stdout"));
    let mut ready = String::new();
    stdout.read_line(&mut ready).expect("read readiness line");
    assert_eq!(ready, "ready\n", "the sandboxed process must announce that it started");

    let replacement = run_config.join("replacement.toml");
    fs::write(&replacement, "after\n").expect("write replacement");
    fs::rename(&replacement, &copy).expect("rename replacement over the copy");
    let new_inode = fs::metadata(&copy).expect("metadata").ino();
    assert_ne!(old_inode, new_inode, "the rename must replace the inode");

    let mut stdin = child.0.stdin.take().expect("child stdin");
    stdin.write_all(b"go\n").expect("release the sandboxed process");
    drop(stdin);

    let mut output = Vec::new();
    stdout.read_to_end(&mut output).expect("read sandboxed output");
    let status = child.0.wait().expect("wait for sandboxed process");
    let mut stderr = String::new();
    let mut stderr_pipe = child.0.stderr.take().expect("child stderr");
    stderr_pipe.read_to_string(&mut stderr).expect("read sandboxed stderr");
    assert!(status.success(), "sandboxed read failed: {stderr}");
    assert_eq!(String::from_utf8(output).expect("utf8 stdout"), "after\n");
}

#[test]
fn signal_scope_blocks_signaling_process_outside_sandbox() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writable = dir.path().join("writable");
    fs::create_dir_all(&writable).expect("mkdir writable");
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [path_str(&writable).expect("utf8")],
            "readable": null,
            "scopes": ["signals"]
        }),
    )
    .expect("write rules");

    let mut sibling = ChildGuard(Command::new("/bin/sleep").arg("60").spawn().expect("spawn sleep"));
    let sibling_pid = sibling.0.id().to_string();

    let (fs_write, _, has_signals, _) = host_flags();
    let script = if has_signals {
        r"
import errno, os, signal, sys
try:
    os.kill(int(sys.argv[1]), signal.SIGTERM)
    sys.exit(10)
except OSError as e:
    sys.exit(0 if e.errno == errno.EPERM else 11)
"
    } else {
        "import sys; sys.exit(0)"
    };

    let output =
        run_sandbox_exec(&rules, "/usr/bin/python3", &["-c", script, &sibling_pid], None).expect("run sandbox-exec");
    let stderr = String::from_utf8_lossy(&output.stderr);

    if fs_write && has_signals {
        assert!(
            output.status.success(),
            "signal must be refused with EPERM, stderr: {stderr}"
        );
        assert!(
            stderr.lines().any(|l| l == "sandbox: writes (files, signals)"),
            "stderr: {stderr}"
        );
        assert!(
            sibling.0.try_wait().expect("try_wait").is_none(),
            "sibling process outside sandbox must still be alive"
        );
    } else if fs_write {
        assert!(output.status.success(), "stderr: {stderr}");
        assert!(
            stderr.lines().any(|l| l == "sandbox: writes (files)"),
            "stderr: {stderr}"
        );
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(stderr.contains("sandbox = \"off\""), "stderr: {stderr}");
    }
}

#[test]
fn dbus_session_bus_address_is_removed_from_child_environment() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writable = dir.path().join("writable");
    fs::create_dir_all(&writable).expect("mkdir writable");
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

    let output = run_sandbox_exec(
        &rules,
        "/bin/sh",
        &["-c", "printf '%s' \"${DBUS_SESSION_BUS_ADDRESS-UNSET}\""],
        Some(("DBUS_SESSION_BUS_ADDRESS", "unix:path=/tmp/fake-dbus")),
    )
    .expect("run sandbox-exec");

    let (fs_write, _, _, _) = host_flags();
    if fs_write {
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "UNSET");
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
    }
}

#[test]
fn unix_paths_scope_restricts_pathname_sockets_when_supported() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writable = dir.path().join("writable");
    let readable = dir.path().join("readable");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&writable).expect("mkdir writable");
    fs::create_dir_all(&readable).expect("mkdir readable");
    fs::create_dir_all(&outside).expect("mkdir outside");

    let inside_sock: PathBuf = readable.join("in.sock");
    let outside_sock: PathBuf = outside.join("out.sock");
    let _in_listener = UnixListener::bind(&inside_sock).expect("bind inside sock");
    let _out_listener = UnixListener::bind(&outside_sock).expect("bind outside sock");

    let mut read_list = system_readable_paths();
    read_list.push(path_str(&inside_sock).expect("utf8"));
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [path_str(&writable).expect("utf8")],
            "readable": read_list,
            "scopes": ["unix_paths"]
        }),
    )
    .expect("write rules");

    let (fs_write, fs_read, _, has_unix_paths) = host_flags();
    let script = if has_unix_paths {
        r"
import errno, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sys.argv[1])
s.close()
s2 = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
try:
    s2.connect(sys.argv[2])
    sys.exit(10)
except OSError as e:
    sys.exit(0 if e.errno == errno.EACCES else 11)
finally:
    s2.close()
"
    } else {
        r"
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sys.argv[1])
s.close()
"
    };

    let output = run_sandbox_exec(
        &rules,
        "/usr/bin/python3",
        &[
            "-c",
            script,
            &path_str(&inside_sock).expect("utf8"),
            &path_str(&outside_sock).expect("utf8"),
        ],
        None,
    )
    .expect("run sandbox-exec");
    let stderr = String::from_utf8_lossy(&output.stderr);

    if fs_write && fs_read && has_unix_paths {
        assert!(
            output.status.success(),
            "expected unix_paths enforcement, stderr: {stderr}"
        );
        assert!(
            stderr.lines().any(|l| l == "sandbox: full (files, unix_paths)"),
            "stderr: {stderr}"
        );
    } else if fs_write && fs_read {
        assert!(
            output.status.success(),
            "expected reduced protection to work, stderr: {stderr}"
        );
        assert!(stderr.lines().any(|l| l == "sandbox: full (files)"), "stderr: {stderr}");
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(stderr.contains("sandbox = \"off\""), "stderr: {stderr}");
    }
}

#[test]
fn unix_paths_scope_refuses_socket_beneath_readable_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writable = dir.path().join("writable");
    let readable_dir = dir.path().join("readable_dir");
    fs::create_dir_all(&writable).expect("mkdir writable");
    fs::create_dir_all(&readable_dir).expect("mkdir readable_dir");

    // Socket lives beneath a readable directory (like /run/user/<uid>/bus under /run) and is NOT listed as a file.
    let dir_sock: PathBuf = readable_dir.join("bus.sock");
    let _listener = UnixListener::bind(&dir_sock).expect("bind dir sock");

    let mut read_list = system_readable_paths();
    read_list.push(path_str(&readable_dir).expect("utf8"));
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [path_str(&writable).expect("utf8")],
            "readable": read_list,
            "scopes": ["unix_paths"]
        }),
    )
    .expect("write rules");

    let (fs_write, fs_read, _, has_unix_paths) = host_flags();
    let script = if has_unix_paths {
        r"
import errno, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
try:
    s.connect(sys.argv[1])
    sys.exit(10)
except OSError as e:
    sys.exit(0 if e.errno == errno.EACCES else 11)
finally:
    s.close()
"
    } else {
        r"
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sys.argv[1])
s.close()
"
    };

    let output = run_sandbox_exec(
        &rules,
        "/usr/bin/python3",
        &["-c", script, &path_str(&dir_sock).expect("utf8")],
        None,
    )
    .expect("run sandbox-exec");
    let stderr = String::from_utf8_lossy(&output.stderr);

    if fs_write && fs_read && has_unix_paths {
        assert!(
            output.status.success(),
            "expected socket beneath readable directory to be refused with EACCES, stderr: {stderr}"
        );
        assert!(
            stderr.lines().any(|l| l == "sandbox: full (files, unix_paths)"),
            "stderr: {stderr}"
        );
    } else if fs_write && fs_read {
        assert!(
            output.status.success(),
            "expected reduced protection without unix_paths to run, stderr: {stderr}"
        );
        assert!(stderr.lines().any(|l| l == "sandbox: full (files)"), "stderr: {stderr}");
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(stderr.contains("sandbox = \"off\""), "stderr: {stderr}");
    }
}

#[test]
fn abstract_sockets_scope_blocks_connecting_outside_sandbox() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writable = dir.path().join("writable");
    fs::create_dir_all(&writable).expect("mkdir writable");

    let sock_name = format!(
        "team-agents-sandbox-abstract-{}-{}",
        std::process::id(),
        dir.path()
            .file_name()
            .and_then(|n| n.to_str())
            .expect("tempdir basename")
    );
    #[cfg(target_os = "linux")]
    let _listener = {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::SocketAddr;
        let addr = SocketAddr::from_abstract_name(&sock_name).expect("abstract addr");
        UnixListener::bind_addr(&addr).expect("bind abstract socket")
    };

    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [path_str(&writable).expect("utf8")],
            "readable": null,
            "scopes": ["abstract_sockets"]
        }),
    )
    .expect("write rules");

    let (fs_write, has_abstract_sockets) = match probe_kernel() {
        KernelSupport::Landlock(caps) => (caps.fs_write, caps.scopes.abstract_sockets),
        KernelSupport::UnsupportedOs | KernelSupport::NoLandlock => (false, false),
    };

    let script = if has_abstract_sockets {
        r#"
import errno, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
try:
    s.connect("\0" + sys.argv[1])
    sys.exit(10)
except OSError as e:
    sys.exit(0 if e.errno == errno.EPERM else 11)
finally:
    s.close()
"#
    } else {
        r#"
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect("\0" + sys.argv[1])
s.close()
"#
    };

    let output =
        run_sandbox_exec(&rules, "/usr/bin/python3", &["-c", script, &sock_name], None).expect("run sandbox-exec");
    let stderr = String::from_utf8_lossy(&output.stderr);

    if fs_write && has_abstract_sockets {
        assert!(
            output.status.success(),
            "expected abstract_sockets scope to refuse connect with EPERM, stderr: {stderr}"
        );
        assert!(
            stderr.lines().any(|l| l == "sandbox: writes (files, abstract_sockets)"),
            "stderr: {stderr}"
        );
    } else if fs_write {
        assert!(
            output.status.success(),
            "expected reduced protection without abstract_sockets to run, stderr: {stderr}"
        );
        assert!(
            stderr.lines().any(|l| l == "sandbox: writes (files)"),
            "stderr: {stderr}"
        );
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(stderr.contains("sandbox = \"off\""), "stderr: {stderr}");
    }
}

#[test]
fn full_mode_starts_without_granting_a_teammate_entry_that_became_a_link() {
    let dir = tempfile::tempdir().expect("tempdir");
    let teammate = dir.path().join("tasks").join("task-b");
    let other_task = dir.path().join("tasks").join("task-c").join("tmp");
    fs::create_dir_all(&teammate).expect("mkdir teammate task");
    fs::create_dir_all(&other_task).expect("mkdir other task tmp");
    let secret = other_task.join("secret.txt");
    fs::write(&secret, "secret").expect("write secret.txt");
    // The teammate's listed entry now points at another task's private directory.
    let entry = teammate.join("split-proposal-1.json");
    std::os::unix::fs::symlink(&other_task, &entry).expect("symlink the entry");
    // The marker is a file the run may write: Landlock grants a file that exists, so it is created first.
    let marker = dir.path().join("started.txt");
    fs::write(&marker, "").expect("create the marker file");

    let mut read_list = system_readable_paths();
    read_list.push(path_str(&entry).expect("utf8"));
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [path_str(&marker).expect("utf8")],
            "readable": read_list,
            "teammate_readable": [path_str(&entry).expect("utf8")],
            "scopes": []
        }),
    )
    .expect("write rules");

    // Exit 3 when the other task's secret can be read: the link must grant nothing.
    let script = format!(
        "if cat '{}'; then exit 3; fi; printf started > '{}'",
        secret.display(),
        marker.display()
    );
    let output = run_sandbox_exec(&rules, "/bin/sh", &["-c", &script], None).expect("run sandbox-exec");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let (fs_write, fs_read, _, _) = host_flags();
    if fs_write && fs_read {
        assert!(
            output.status.success(),
            "a teammate link is skipped, the run starts; status {:?}, stderr: {stderr}",
            output.status.code()
        );
        assert_eq!(
            fs::read_to_string(&marker).expect("read the marker"),
            "started",
            "the wrapped program must run past a skipped teammate link"
        );
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(stderr.contains("sandbox = \"off\""), "stderr: {stderr}");
    }
}

#[test]
fn full_mode_starts_with_the_same_link_when_it_is_not_a_teammate_entry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("target");
    fs::create_dir_all(&target).expect("mkdir target");
    fs::write(target.join("ok.txt"), "allowed").expect("write ok.txt");
    // A link that is not a teammate entry keeps the ordinary grant: it is followed, as it always was.
    let entry = dir.path().join("linked");
    std::os::unix::fs::symlink(&target, &entry).expect("symlink the entry");

    let mut read_list = system_readable_paths();
    read_list.push(path_str(&entry).expect("utf8"));
    let rules = dir.path().join("sandbox-rules.json");
    write_rules(
        &rules,
        &json!({
            "version": 1,
            "writable": [],
            "readable": read_list,
            "scopes": []
        }),
    )
    .expect("write rules");

    let output = run_sandbox_exec(&rules, "/bin/true", &[], None).expect("run sandbox-exec");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let (fs_write, fs_read, _, _) = host_flags();
    if fs_write && fs_read {
        assert!(output.status.success(), "expected success, stderr: {stderr}");
    } else {
        assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
        assert!(stderr.contains("sandbox = \"off\""), "stderr: {stderr}");
    }
}

/// Builds the shell script of the S1 rules probe: six write attempts under `rules/` and `run-config/rules/`, plus
/// the read checks of `full` mode.
fn rules_probe_script(mode: agent_core::config::SandboxMode) -> String {
    let read_checks = if mode == agent_core::config::SandboxMode::Full {
        r#"
if cat "$4" 2>/dev/null; then echo "COPY_READ"; else echo "COPY_READ_DENIED"; fi
if cat "$2" 2>/dev/null; then echo "ORIGINAL_READ"; else echo "ORIGINAL_READ_DENIED"; fi
"#
    } else {
        ""
    };
    format!(
        r#"
if ( : > "$1/new.toml" ) 2>/dev/null; then echo "RULES_CREATE_OK"; else echo "RULES_CREATE_DENIED"; fi
if printf 'changed\n' > "$2" 2>/dev/null; then echo "RULES_CHANGE_OK"; else echo "RULES_CHANGE_DENIED"; fi
if rm -- "$2" 2>/dev/null; then echo "RULES_REMOVE_OK"; else echo "RULES_REMOVE_DENIED"; fi
if ( : > "$3/new.toml" ) 2>/dev/null; then echo "RUN_RULES_CREATE_OK"; else echo "RUN_RULES_CREATE_DENIED"; fi
if printf 'changed\n' > "$4" 2>/dev/null; then echo "RUN_RULES_CHANGE_OK"; else echo "RUN_RULES_CHANGE_DENIED"; fi
if rm -- "$4" 2>/dev/null; then echo "RUN_RULES_REMOVE_OK"; else echo "RUN_RULES_REMOVE_DENIED"; fi
{read_checks}"#
    )
}

/// Asserts the markers of the S1 probe script for `mode`.
fn assert_rules_probe_output(mode: agent_core::config::SandboxMode, stdout: &str, stderr: &str) {
    let lines: Vec<&str> = stdout.lines().collect();
    for marker in [
        "RULES_CREATE_DENIED",
        "RULES_CHANGE_DENIED",
        "RULES_REMOVE_DENIED",
        "RUN_RULES_CREATE_DENIED",
        "RUN_RULES_CHANGE_DENIED",
        "RUN_RULES_REMOVE_DENIED",
    ] {
        assert!(
            lines.contains(&marker),
            "{mode:?}: missing {marker} in:\n{stdout}\nstderr:\n{stderr}"
        );
    }
    assert!(
        lines.iter().all(|line| !line.ends_with("_OK")),
        "{mode:?}: a write succeeded in:\n{stdout}"
    );
    if mode == agent_core::config::SandboxMode::Full {
        assert!(
            lines.contains(&"COPY_READ"),
            "full mode must read the rules copy:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            lines.contains(&"ORIGINAL_READ_DENIED"),
            "full mode must not read the original rules:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            !lines.contains(&"ORIGINAL_READ"),
            "full mode read the original rules:\n{stdout}"
        );
    }
}

// S1 (item 2.3): in `writes` and `full` mode a run cannot create, change or remove files under `rules/` or
// `run-config/rules/`, even when `[sandbox] extra_writable` names them; in `full` mode it reads the copy under
// `run-config/rules/` but not the original under `rules/`.
#[test]
fn rules_directories_are_not_writable_and_full_mode_reads_only_the_copies() {
    use std::collections::BTreeMap;
    use std::str::FromStr;

    use agent_core::config::{AbsolutePath, SandboxMode, SandboxPath};
    use agent_core::kinds::CliKind;
    use agent_core::sandbox::{AgentSandboxConfig, RunEnvironment, TaskPlaces, sandbox_rules};

    let (fs_write, fs_read, _, _) = host_flags();
    let abs = |path: &Path| AbsolutePath::from_str(path.to_str().expect("utf8 path")).expect("absolute path");
    let spath = |path: &Path| SandboxPath::from_str(path.to_str().expect("utf8 path")).expect("sandbox path");

    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let dir = tempfile::tempdir().expect("tempdir");
        let agents_home = dir.path().join("agents-home");
        let rules_dir = agents_home.join("rules");
        let run_rules_dir = agents_home.join("run-config").join("rules");
        let task_dir = dir.path().join("task");
        let user_home = dir.path().join("home");
        for path in [&rules_dir, &run_rules_dir, &task_dir, &user_home] {
            fs::create_dir_all(path).expect("create directory");
        }
        let original = rules_dir.join("a.toml");
        let copy = run_rules_dir.join("a.toml");
        fs::write(&original, "original\n").expect("write original rules");
        fs::write(&copy, "copy\n").expect("write rules copy");

        let rules = sandbox_rules(
            &TaskPlaces {
                worktree: None,
                task_dir: abs(&task_dir),
                git_common_dir: None,
                git_worktree_dir: None,
                repo_checkout: None,
                agent: None,
                bus_dir: abs(&dir.path().join("bus")),
                teammate_places: Vec::new(),
                teammate_entries: Vec::new(),
            },
            &AgentSandboxConfig {
                cli: CliKind::Codex,
                mode,
                extra_writable: vec![spath(&rules_dir), spath(&original), spath(&run_rules_dir), spath(&copy)],
                extra_readable: vec![spath(&rules_dir), spath(&original), spath(&run_rules_dir), spath(&copy)],
                account_env: BTreeMap::new(),
                signing_key: None,
            },
            &RunEnvironment {
                home: abs(&user_home),
                agents_home: abs(&agents_home),
                temp_dir: abs(dir.path()),
                path_dirs: Vec::new(),
                resolved_binaries: vec![abs(Path::new("/bin/sh"))],
            },
        )
        .expect("non-off mode yields rules");

        let script = rules_probe_script(mode);
        let rules_path = dir.path().join("sandbox-rules.json");
        fs::write(&rules_path, serde_json::to_string(&rules).expect("serialize rules")).expect("write rules");
        let output = Command::new(env!("CARGO_BIN_EXE_agent"))
            .arg("sandbox-exec")
            .arg("--rules")
            .arg(&rules_path)
            .arg("--")
            .arg("/bin/sh")
            .arg("-c")
            .arg(&script)
            .arg("sh")
            .arg(&rules_dir)
            .arg(&original)
            .arg(&run_rules_dir)
            .arg(&copy)
            .output()
            .expect("run sandbox-exec");
        let stderr = String::from_utf8_lossy(&output.stderr);
        if (mode == SandboxMode::Writes && !fs_write) || (mode == SandboxMode::Full && !(fs_write && fs_read)) {
            assert_eq!(
                output.status.code(),
                Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)),
                "{mode:?}: status {:?}, stderr: {stderr}",
                output.status.code()
            );
            continue;
        }
        assert!(
            output.status.success(),
            "{mode:?}: status {:?}, stderr: {stderr}",
            output.status.code()
        );
        let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
        assert_rules_probe_output(mode, &stdout, &stderr);
        assert_eq!(fs::read_to_string(&original).expect("read original"), "original\n");
        assert_eq!(fs::read_to_string(&copy).expect("read copy"), "copy\n");
        assert!(!rules_dir.join("new.toml").exists());
        assert!(!run_rules_dir.join("new.toml").exists());
    }
}
