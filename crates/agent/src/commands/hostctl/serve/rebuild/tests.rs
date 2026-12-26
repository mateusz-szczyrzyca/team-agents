//! Unit tests of the decisions of a rebuild that the process tests cannot reach: how many passes a rebuild may make.

use super::{MAX_PASSES, may_start_over};
use super::{RebuildError, run_output};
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

#[tokio::test]
async fn a_timed_out_step_stops_the_processes_it_started_in_other_groups() {
    let dir = tempfile::tempdir().expect("temp dir");
    let pid_file = dir.path().join("descendant.pid");
    // The descendant gets a session of its own, so only a walk of the process tree reaches it.
    let mut command = ProcessCommand::new("sh");
    command
        .arg("-c")
        .arg("setsid sleep 60 & echo $! > \"$1\"; wait")
        .arg("sh")
        .arg(&pid_file);

    let result = run_output("build", command, Duration::from_secs(2)).await;

    assert!(
        matches!(result, Err(RebuildError::Hung { .. })),
        "a step that outlives its bound is reported as hung"
    );
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("the descendant wrote its pid")
        .trim()
        .parse()
        .expect("the pid is a number");
    assert!(!is_alive(pid), "the descendant is stopped before the step is reported");
}
