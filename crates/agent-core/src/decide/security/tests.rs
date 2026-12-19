//! Tests for security check decisions.

use std::num::NonZeroU32;

use crate::config::SecurityCheck;
use crate::decide::security::{SecurityStep, next};
use crate::ids::{AgentName, TaskId};
use crate::state::{CommitId, SecurityCheckState, SecurityState};

/// A commit ID for tests.
fn commit_id() -> CommitId {
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap()
}

/// Another commit ID for tests.
fn other_commit_id() -> CommitId {
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".parse().unwrap()
}

#[test]
fn off_always_returns_not_asked() {
    let check = SecurityCheck::Off;
    let touches_paths = true;
    let item_tip = commit_id();
    let current = None;

    let step = next(check, touches_paths, &item_tip, current);

    assert_eq!(step, SecurityStep::NotAsked);
}

#[test]
fn paths_untouched_no_state_returns_skip_then_same_tip_skipped_merge() {
    let check = SecurityCheck::Paths;
    let touches_paths = false;
    let item_tip = commit_id();
    let current = None;

    let step = next(check, touches_paths, &item_tip, current);

    assert_eq!(step, SecurityStep::Skip);

    // Test same tip Skipped Merge
    let current = SecurityCheckState {
        tip: item_tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Skipped,
    };

    let step = next(check, touches_paths, &item_tip, Some(&current));

    assert_eq!(step, SecurityStep::Merge);
}

#[test]
fn always_no_state_returns_start() {
    let check = SecurityCheck::Always;
    let touches_paths = false; // doesn't matter for Always
    let item_tip = commit_id();
    let current = None;

    let step = next(check, touches_paths, &item_tip, current);

    assert_eq!(step, SecurityStep::Start);
}

#[test]
fn always_stale_tip_returns_start_regardless_state() {
    let check = SecurityCheck::Always;
    let touches_paths = false; // doesn't matter for Always
    let item_tip = commit_id();
    let stale_tip = other_commit_id();
    let current = SecurityCheckState {
        tip: stale_tip,
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Running,
    };

    let step = next(check, touches_paths, &item_tip, Some(&current));

    assert_eq!(step, SecurityStep::Start);
}

#[test]
fn running_returns_wait() {
    let check = SecurityCheck::Always;
    let touches_paths = false;
    let item_tip = commit_id();
    let current = SecurityCheckState {
        tip: item_tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Running,
    };

    let step = next(check, touches_paths, &item_tip, Some(&current));

    assert_eq!(step, SecurityStep::Wait);
}

#[test]
fn passed_skipped_allowed_returns_merge() {
    for state in &[SecurityState::Passed, SecurityState::Skipped, SecurityState::Allowed] {
        let check = SecurityCheck::Always;
        let touches_paths = false;
        let item_tip = commit_id();
        let current = SecurityCheckState {
            tip: item_tip.clone(),
            task: Some("task-20261111-153001-k3x9".parse().unwrap()),
            agent: Some("investigator".parse().unwrap()),
            state: state.clone(),
        };

        let step = next(check, touches_paths, &item_tip, Some(&current));

        assert_eq!(step, SecurityStep::Merge, "Failed for state {:?}", state);
    }
}

#[test]
fn blocked_refused_returns_fix_pass() {
    for state in &[SecurityState::Blocked, SecurityState::Refused] {
        let check = SecurityCheck::Always;
        let touches_paths = false;
        let item_tip = commit_id();
        let current = SecurityCheckState {
            tip: item_tip.clone(),
            task: Some("task-20261111-153001-k3x9".parse().unwrap()),
            agent: Some("investigator".parse().unwrap()),
            state: state.clone(),
        };

        let step = next(check, touches_paths, &item_tip, Some(&current));

        assert_eq!(step, SecurityStep::FixPass, "Failed for state {:?}", state);
    }
}

#[test]
fn asking_human_returns_wait() {
    let check = SecurityCheck::Always;
    let touches_paths = false;
    let item_tip = commit_id();
    let current = SecurityCheckState {
        tip: item_tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::AskingHuman {
            question: NonZeroU32::MIN,
        },
    };

    let step = next(check, touches_paths, &item_tip, Some(&current));

    assert_eq!(step, SecurityStep::Wait);
}
