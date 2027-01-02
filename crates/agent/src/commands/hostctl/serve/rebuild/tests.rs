//! Unit tests of the decisions of a rebuild that the process tests cannot reach: how many passes a rebuild may make.

use super::super::restart::{MainMoved, Stop};
use super::super::tests::{service_with_wait, spawn_blocking_daemon};
use super::{
    Halt, MAIN_POLL, MAX_PASSES, Pass, RebuildError, build_unit_name, may_start_over, rebuild_passes, run_unit,
};
use super::{StuckUnit, release_stuck, run_build_unit};
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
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

/// A watch on `origin/main` that reports a move once `moves_at` has passed; `None` never moves.
struct MovesAt {
    /// The instant from which the watch reports that `origin/main` moved.
    moves_at: Option<tokio::time::Instant>,
}

impl MainMoved for MovesAt {
    fn moved(&mut self) -> impl std::future::Future<Output = bool> + Send {
        std::future::ready(self.moves_at.is_some_and(|at| tokio::time::Instant::now() >= at))
    }
}

/// A rebuild whose origin/main moves while its first pass waits keeps the deadline of that first pass: the second
/// pass is refused at the first deadline, not one `wait_minutes` later.
#[tokio::test(start_paused = true)]
async fn a_rebuild_that_starts_over_keeps_its_first_deadline() {
    let dir = tempfile::tempdir().expect("temp dir");
    let service = service_with_wait(dir.path(), 2);
    let daemon = spawn_blocking_daemon(&service.daemon_socket);
    let start = tokio::time::Instant::now();
    let builds = AtomicU32::new(0);
    let builds_ref = &builds;
    let result = rebuild_passes(&service.rebuild, &service, move |pass| async move {
        builds_ref.fetch_add(1, Ordering::SeqCst);
        let watch = MovesAt {
            moves_at: (pass == Pass::First).then(|| start + MAIN_POLL),
        };
        Ok((String::from("000000000000"), watch))
    })
    .await;
    let elapsed = start.elapsed();
    daemon.abort();
    assert_eq!(
        builds.load(Ordering::SeqCst),
        2,
        "the rebuild built the first pass and started over once"
    );
    assert_eq!(
        elapsed,
        Duration::from_secs(120),
        "the start-over waited only what was left of the first deadline"
    );
    let text = match result {
        Err(Halt::Restart(Stop::Refused(text))) => text,
        Err(Halt::Refused(text)) => panic!("refused before the restart: {text}"),
        Err(Halt::Restart(Stop::Moved)) => panic!("origin/main moved again"),
        Err(Halt::Restart(Stop::Failed(_))) => panic!("the restart failed"),
        Err(Halt::Failed(_)) => panic!("the rebuild failed"),
        Ok(reply) => panic!("the rebuild was not refused: {reply}"),
    };
    assert!(
        text.contains("still blocked after 2 minutes"),
        "the refusal names the configured wait: {text}"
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

/// A fake `systemctl` that appends its arguments to `calls` and fails every call.
fn failing_systemctl(calls: &Path) -> String {
    format!("echo \"$@\" >> '{}'\nexit 1\n", calls.display())
}

/// A fake `systemctl` that appends its arguments to `calls` and succeeds.
fn succeeding_systemctl(calls: &Path) -> String {
    format!("echo \"$@\" >> '{}'\nexit 0\n", calls.display())
}

/// The `systemd-run` command of a build unit named `unit` that runs `script` with `sh -c`, through the fake
/// `systemd-run` of this module.
fn unit_command(systemd_run: &Path, unit: &str, script: &str) -> ProcessCommand {
    let mut command = ProcessCommand::new(systemd_run);
    command
        .args([
            "--user",
            "--wait",
            "--pipe",
            "--collect",
            "--quiet",
            "-p",
            "RuntimeMaxSec=60",
        ])
        .arg(format!("--unit={unit}"))
        .args(["--", "sh", "-c", script]);
    command
}

/// The stop command of the unit `unit` as the fake `systemctl` at `systemctl` is run, program first.
fn stop_command(systemctl: &Path, unit: &str) -> ProcessCommand {
    let mut stop = ProcessCommand::new(systemctl);
    stop.args(["--user", "stop", unit]);
    stop
}

/// The stop argv that `StuckUnit` records for the unit `unit` stopped by the fake `systemctl` at `systemctl`.
fn stop_argv(systemctl: &Path, unit: &str) -> Vec<OsString> {
    vec![
        systemctl.as_os_str().to_owned(),
        OsString::from("--user"),
        OsString::from("stop"),
        OsString::from(unit),
    ]
}

#[tokio::test]
async fn a_failed_stop_of_a_timed_out_unit_is_recorded_as_stuck() {
    let dir = tempfile::tempdir().expect("temp dir");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("bin directory");
    let calls = dir.path().join("systemctl.log");
    let systemd_run = write_script(&bin, "systemd-run", FAKE_SYSTEMD_RUN);
    let systemctl = write_script(&bin, "systemctl", &failing_systemctl(&calls));
    let command = unit_command(&systemd_run, "team-agents-rebuild-stuck", "sleep 2");
    let stop = stop_command(&systemctl, "team-agents-rebuild-stuck");
    let stuck = StuckUnit::default();

    let result = run_build_unit("the build command", command, stop, Duration::from_secs(1), &stuck).await;

    assert!(
        matches!(result, Err(RebuildError::Ended { .. })),
        "a stop that fails is returned, got {result:?}"
    );
    assert_eq!(
        stuck.recorded(),
        Some(stop_argv(&systemctl, "team-agents-rebuild-stuck")),
        "the unit whose stop failed is recorded with the stop that failed"
    );
}

#[tokio::test]
async fn a_cancelled_unit_whose_stop_fails_is_recorded_as_stuck() {
    let dir = tempfile::tempdir().expect("temp dir");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("bin directory");
    let calls = dir.path().join("systemctl.log");
    let systemd_run = write_script(&bin, "systemd-run", FAKE_SYSTEMD_RUN);
    let systemctl = write_script(&bin, "systemctl", &failing_systemctl(&calls));
    let command = unit_command(&systemd_run, "team-agents-rebuild-cancelled", "sleep 2");
    let stop = stop_command(&systemctl, "team-agents-rebuild-cancelled");
    let stuck = StuckUnit::default();

    let cancelled = tokio::time::timeout(
        Duration::from_secs(1),
        run_build_unit("the build command", command, stop, Duration::from_secs(60), &stuck),
    )
    .await;

    let Err(_elapsed) = cancelled else {
        panic!("the build was still running when its request was cancelled");
    };
    assert_eq!(
        stuck.recorded(),
        Some(stop_argv(&systemctl, "team-agents-rebuild-cancelled")),
        "a cancelled request whose stop fails leaves its unit recorded"
    );
}

#[tokio::test]
async fn a_stuck_unit_is_refused_until_its_stop_is_confirmed() {
    let dir = tempfile::tempdir().expect("temp dir");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("bin directory");
    let calls = dir.path().join("systemctl.log");
    let systemd_run = write_script(&bin, "systemd-run", FAKE_SYSTEMD_RUN);
    let systemctl = write_script(&bin, "systemctl", &failing_systemctl(&calls));
    let command = unit_command(&systemd_run, "team-agents-rebuild-stuck", "sleep 2");
    let stop = stop_command(&systemctl, "team-agents-rebuild-stuck");
    let stuck = StuckUnit::default();
    let timed_out = run_build_unit("the build command", command, stop, Duration::from_secs(1), &stuck).await;
    assert!(
        matches!(timed_out, Err(RebuildError::Ended { .. })),
        "the first stop fails, got {timed_out:?}"
    );

    let refused = release_stuck(&stuck).await;

    assert!(
        matches!(refused, Err(RebuildError::Ended { .. })),
        "a stop that fails again refuses the rebuild, got {refused:?}"
    );
    assert!(
        stuck.recorded().is_some(),
        "a stop that failed again keeps the unit recorded"
    );
    write_script(&bin, "systemctl", &succeeding_systemctl(&calls));
    release_stuck(&stuck)
        .await
        .expect("a confirmed stop releases the record");
    assert_eq!(stuck.recorded(), None, "a confirmed stop forgets the unit");
}

#[tokio::test]
async fn a_cancelled_unit_whose_stop_hangs_is_given_up_after_a_bound_and_recorded() {
    let dir = tempfile::tempdir().expect("temp dir");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("bin directory");
    let systemd_run = write_script(&bin, "systemd-run", FAKE_SYSTEMD_RUN);
    // The stop is the sleep itself, so a stop that is killed is a stop that has ended.
    let systemctl = write_script(&bin, "systemctl", "exec sleep 30\n");
    let command = unit_command(&systemd_run, "team-agents-rebuild-hung", "sleep 2");
    let stop = stop_command(&systemctl, "team-agents-rebuild-hung");
    let stuck = StuckUnit::default();

    let cancelled = tokio::time::timeout(
        Duration::from_secs(1),
        run_build_unit("the build command", command, stop, Duration::from_secs(60), &stuck),
    )
    .await;

    let Err(_elapsed) = cancelled else {
        panic!("the build was still running when its request was cancelled");
    };
    assert_eq!(
        stuck.recorded(),
        Some(stop_argv(&systemctl, "team-agents-rebuild-hung")),
        "a stop that does not end within the bound is killed, and the unit is recorded as stuck"
    );
}
