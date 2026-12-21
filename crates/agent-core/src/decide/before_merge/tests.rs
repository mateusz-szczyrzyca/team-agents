//! The next step before merging an approved per-item pull request: one case per row of the decision.

use std::num::NonZeroI32;
use std::str::FromStr;

use super::*;
use crate::config::AbsolutePath;
use crate::state::Timestamp;

/// A commit ID of forty copies of `digit`.
fn commit(digit: char) -> CommitId {
    CommitId::from_str(&digit.to_string().repeat(40)).expect("a valid commit id")
}

/// A gate result of the commit `head` with the outcome `outcome`.
fn gate(head: &CommitId, outcome: GateOutcome) -> GateResult {
    GateResult {
        head: head.clone(),
        finished_at: Timestamp::from_str("2026-11-16T10:00:00Z").expect("a valid timestamp"),
        outcome,
        log: AbsolutePath::from_str("/home/tasks/t/gate-1.log").expect("a valid path"),
        check: None,
    }
}

/// A failed gate outcome with a non-zero exit code.
fn failed() -> GateOutcome {
    GateOutcome::Failed {
        exit_code: NonZeroI32::new(2).expect("a non-zero exit code"),
    }
}

/// An approved per-item pull request whose branch does not hold the base, with a waiting holder and a clean tree.
fn facts() -> BeforeMerge {
    BeforeMerge {
        holds_base: false,
        head: commit('a'),
        gate: None,
        holder: TaskStatus::Waiting,
        tree_clean: true,
        base_merge_conflicted: false,
    }
}

#[test]
fn a_branch_that_does_not_hold_the_base_is_brought_up_to_date() {
    assert_eq!(before_merge(&facts()), MergeStep::UpdateBase);
}

#[test]
fn a_running_holder_is_waited_for() {
    let facts = BeforeMerge {
        holder: TaskStatus::Running,
        ..facts()
    };

    assert_eq!(before_merge(&facts), MergeStep::WaitHolder);
}

#[test]
fn a_waiting_holder_with_a_dirty_tree_is_waited_for() {
    let facts = BeforeMerge {
        tree_clean: false,
        ..facts()
    };

    assert_eq!(before_merge(&facts), MergeStep::WaitHolder);
}

#[test]
fn a_conflicted_base_merge_takes_the_conflict_path() {
    let facts = BeforeMerge {
        base_merge_conflicted: true,
        ..facts()
    };

    assert_eq!(before_merge(&facts), MergeStep::Conflict);
}

#[test]
fn a_branch_that_holds_the_base_without_a_gate_starts_the_gate() {
    let facts = BeforeMerge {
        holds_base: true,
        ..facts()
    };

    assert_eq!(before_merge(&facts), MergeStep::StartGate);
}

#[test]
fn a_gate_that_failed_at_the_head_sends_the_holder_back() {
    let facts = BeforeMerge {
        holds_base: true,
        ..facts()
    };
    let facts = BeforeMerge {
        gate: Some(gate(&facts.head, failed())),
        ..facts
    };

    assert_eq!(before_merge(&facts), MergeStep::GateFailed);
}

#[test]
fn a_gate_that_passed_at_the_head_is_merged() {
    let facts = BeforeMerge {
        holds_base: true,
        ..facts()
    };
    let facts = BeforeMerge {
        gate: Some(gate(&facts.head, GateOutcome::Passed)),
        ..facts
    };

    assert_eq!(before_merge(&facts), MergeStep::Merge);
}

#[test]
fn a_gate_at_an_older_head_starts_the_gate_again() {
    let facts = BeforeMerge {
        holds_base: true,
        gate: Some(gate(&commit('b'), GateOutcome::Passed)),
        ..facts()
    };

    assert_eq!(before_merge(&facts), MergeStep::StartGate);
}
