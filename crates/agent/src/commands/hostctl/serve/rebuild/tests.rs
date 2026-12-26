//! Unit tests of the decisions of a rebuild that the process tests cannot reach: how many passes a rebuild may make.

use super::{MAX_PASSES, may_start_over};
use super::{RebuildError, build_unit_name, run_unit};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command as ProcessCommand;

#[test]
fn a_rebuild_starts_over_only_while_it_has_passes_left() {
    assert!(may_start_over(1), "the first pass may be followed by a start-over");
    assert!(may_start_over(MAX_PASSES - 1), "the last start-over is allowed");
    assert!(
        !may_start_over(MAX_PASSES),
        "a rebuild that used all its passes is refused"
    );
}

/// A fake `systemd-run` of the tests: it runs the command after `--` as a unit named by `--unit=`, with the variables
/// of `--setenv=` and in `--working-directory=`, and gives its status. Every process of the unit carries the name of
/// the unit in `TEAM_AGENTS_FAKE_UNIT`, which is how the fake `systemctl` finds them.
const FAKE_SYSTEMD_RUN: &str = r#"unit=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --) shift; break ;;
    --unit=*) unit="${1#--unit=}" ;;
    --setenv=*) export "${1#--setenv=}" ;;
    --working-directory=*) cd "${1#--working-directory=}" || exit 1 ;;
    -p) shift ;;
  esac
  shift
done
export TEAM_AGENTS_FAKE_UNIT="$unit"
"$@" &
wait $!
"#;

/// A fake `systemctl` of the tests: it appends its arguments to LOG. `--user stop UNIT` kills every process that carries
/// the name of UNIT and returns once each one has ended (a zombie has ended).
const FAKE_SYSTEMCTL: &str = r#"echo "$@" >> 'LOG'
if [ "$1" = "--user" ] && [ "$2" = "stop" ]; then
  for p in /proc/[0-9]*; do
    if tr '\0' '\n' < "$p/environ" 2>/dev/null | grep -qx "TEAM_AGENTS_FAKE_UNIT=$3"; then
      pid="${p#/proc/}"
      kill -KILL "$pid" 2>/dev/null
      while [ -d "/proc/$pid" ] && [ "$(sed 's/.*) //' "/proc/$pid/stat" 2>/dev/null | cut -c1)" != Z ]; do :; done
    fi
  done
fi
exit 0
"#;

/// Writes the executable script `name` into `dir`, with `body` after its shebang line.
fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}")).expect("write the script");
    let mut permissions = std::fs::metadata(&path).expect("script metadata").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).expect("make the script executable");
    path
}

/// Whether the process `pid` still runs: a zombie has ended, and a process that is gone has ended too.
fn is_alive(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|rest| !rest.trim_start().starts_with('Z')),
        Err(_) => false,
    }
}

#[test]
fn a_build_unit_name_starts_with_the_prefix_and_differs_by_process() {
    let name = build_unit_name(42, "abc123");

    assert!(
        name.starts_with("team-agents-rebuild-"),
        "the unit name says what it is: {name:?}"
    );
    assert_ne!(
        build_unit_name(43, "abc123"),
        name,
        "two daemons building the same commit name different units"
    );
}

#[tokio::test]
async fn a_timed_out_build_unit_is_stopped_with_every_process_in_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("bin directory");
    let calls = dir.path().join("systemctl.log");
    let systemd_run = write_script(&bin, "systemd-run", FAKE_SYSTEMD_RUN);
    let systemctl = write_script(
        &bin,
        "systemctl",
        &FAKE_SYSTEMCTL.replace("LOG", &calls.to_string_lossy()),
    );
    let pid_file = dir.path().join("descendant.pid");
    // The descendant gets a session of its own: only the unit, not the process group, reaches it.
    let mut command = ProcessCommand::new(&systemd_run);
    command
        .args([
            "--user",
            "--wait",
            "--pipe",
            "--collect",
            "--quiet",
            "-p",
            "RuntimeMaxSec=60",
            "--unit=team-agents-rebuild-test",
            "--setenv=IMAGE=localhost/team-agents:main-abc",
            "--",
            "sh",
            "-c",
            "setsid sleep 60 & echo $! > \"$1\"; wait",
            "sh",
        ])
        .arg(&pid_file);
    let mut stop = ProcessCommand::new(&systemctl);
    stop.args(["--user", "stop", "team-agents-rebuild-test"]);

    let result = run_unit("the build command", command, stop, Duration::from_secs(5)).await;

    assert!(
        matches!(result, Err(RebuildError::Hung { .. })),
        "a unit that outlives its bound is reported as hung, got {result:?}"
    );
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("the descendant wrote its pid")
        .trim()
        .parse()
        .expect("the pid is a number");
    assert!(
        !is_alive(pid),
        "the descendant of the unit is stopped before the step is reported"
    );
    assert_eq!(
        std::fs::read_to_string(&calls).expect("the fake systemctl was called"),
        "--user stop team-agents-rebuild-test\n",
        "the unit is stopped once, by name"
    );
}

#[tokio::test]
async fn a_cancelled_build_unit_is_stopped_with_every_process_in_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("bin directory");
    let calls = dir.path().join("systemctl.log");
    let systemd_run = write_script(&bin, "systemd-run", FAKE_SYSTEMD_RUN);
    let systemctl = write_script(
        &bin,
        "systemctl",
        &FAKE_SYSTEMCTL.replace("LOG", &calls.to_string_lossy()),
    );
    let pid_file = dir.path().join("descendant.pid");
    // The descendant gets a session of its own: only the unit, not the process group, reaches it.
    let mut command = ProcessCommand::new(&systemd_run);
    command
        .args([
            "--user",
            "--wait",
            "--pipe",
            "--collect",
            "--quiet",
            "-p",
            "RuntimeMaxSec=60",
            "--unit=team-agents-rebuild-cancelled",
            "--setenv=IMAGE=localhost/team-agents:main-abc",
            "--",
            "sh",
            "-c",
            "setsid sleep 60 & echo $! > \"$1\"; wait",
            "sh",
        ])
        .arg(&pid_file);
    let mut stop = ProcessCommand::new(&systemctl);
    stop.args(["--user", "stop", "team-agents-rebuild-cancelled"]);

    // The request is cancelled while the build still runs: its step future is dropped before the bound of the unit.
    let cancelled = tokio::time::timeout(
        Duration::from_secs(2),
        run_unit("the build command", command, stop, Duration::from_secs(60)),
    )
    .await;

    let Err(_elapsed) = cancelled else {
        panic!("the build was still running when its request was cancelled");
    };
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap_or_default(),
        "--user stop team-agents-rebuild-cancelled\n",
        "a cancelled request stops its unit by name"
    );
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("the descendant wrote its pid")
        .trim()
        .parse()
        .expect("the pid is a number");
    assert!(
        !is_alive(pid),
        "the descendant of the unit is stopped when its request is cancelled"
    );
}
