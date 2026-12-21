//! The merge steps of a repository with a release table: one case per row.

use std::str::FromStr;

use super::*;
use crate::config::AbsolutePath;
use crate::state::{GateOutcome, GateResult, Timestamp};

/// A commit ID of forty copies of `digit`.
fn commit(digit: char) -> CommitId {
    CommitId::from_str(&digit.to_string().repeat(40)).expect("a valid commit id")
}

/// The facts of an approved pull request whose branch does not hold the base, with a waiting holder and a clean tree.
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

/// The release facts of a branch that has a fragment and no release commit.
fn fresh() -> ReleaseFacts {
    ReleaseFacts {
        fragment_in_head: true,
        pending_release: None,
    }
}

/// A gate result of `head` with the outcome `outcome`.
fn gate(head: &CommitId, outcome: GateOutcome) -> GateResult {
    GateResult {
        head: head.clone(),
        finished_at: Timestamp::from_str("2026-11-16T10:00:00Z").expect("a valid timestamp"),
        outcome,
        log: AbsolutePath::from_str("/home/tasks/t/gate-1.log").expect("a valid path"),
        check: None,
    }
}

#[test]
fn a_branch_that_holds_the_base_and_has_the_fragment_gets_its_release_commit() {
    let facts = BeforeMerge {
        holds_base: true,
        ..facts()
    };

    assert_eq!(before_merge_release(&facts, &fresh()), MergeStep::Release);
}

#[test]
fn a_release_commit_in_force_is_reverted_before_the_base_is_merged() {
    let release = ReleaseFacts {
        fragment_in_head: false,
        pending_release: Some(commit('b')),
    };

    assert_eq!(before_merge_release(&facts(), &release), MergeStep::RevertRelease);
}

#[test]
fn a_branch_without_a_release_commit_takes_the_base_as_before() {
    assert_eq!(before_merge_release(&facts(), &fresh()), MergeStep::UpdateBase);
}

#[test]
fn a_released_branch_that_holds_the_base_is_gated() {
    let facts = BeforeMerge {
        holds_base: true,
        ..facts()
    };
    let release = ReleaseFacts {
        fragment_in_head: false,
        pending_release: Some(commit('b')),
    };

    assert_eq!(before_merge_release(&facts, &release), MergeStep::StartGate);
}

#[test]
fn a_released_branch_whose_gate_passed_is_merged() {
    let head = commit('a');
    let facts = BeforeMerge {
        holds_base: true,
        gate: Some(gate(&head, GateOutcome::Passed)),
        ..facts()
    };
    let release = ReleaseFacts {
        fragment_in_head: false,
        pending_release: Some(commit('b')),
    };

    assert_eq!(before_merge_release(&facts, &release), MergeStep::Merge);
}

#[test]
fn the_release_waits_while_the_holder_works() {
    let facts = BeforeMerge {
        holds_base: true,
        holder: TaskStatus::Running,
        ..facts()
    };

    assert_eq!(before_merge_release(&facts, &fresh()), MergeStep::WaitHolder);
}

#[test]
fn the_release_waits_while_the_tree_is_not_clean() {
    let facts = BeforeMerge {
        holds_base: true,
        tree_clean: false,
        ..facts()
    };

    assert_eq!(before_merge_release(&facts, &fresh()), MergeStep::WaitHolder);
}

#[test]
fn the_revert_waits_while_the_holder_works() {
    let facts = BeforeMerge {
        holder: TaskStatus::Running,
        ..facts()
    };
    let release = ReleaseFacts {
        fragment_in_head: false,
        pending_release: Some(commit('b')),
    };

    assert_eq!(before_merge_release(&facts, &release), MergeStep::WaitHolder);
}

#[test]
fn a_conflict_of_the_last_base_merge_is_not_reverted_again() {
    let facts = BeforeMerge {
        base_merge_conflicted: true,
        ..facts()
    };
    let release = ReleaseFacts {
        fragment_in_head: false,
        pending_release: Some(commit('b')),
    };

    assert_eq!(before_merge_release(&facts, &release), MergeStep::Conflict);
}

#[test]
fn a_passed_gate_does_not_skip_the_release_of_a_fragment_still_in_the_head() {
    let head = commit('a');
    let facts = BeforeMerge {
        holds_base: true,
        gate: Some(gate(&head, GateOutcome::Passed)),
        ..facts()
    };

    assert_eq!(before_merge_release(&facts, &fresh()), MergeStep::Release);
}

#[test]
fn a_passed_gate_with_a_fragment_waits_while_the_holder_works() {
    let head = commit('a');
    let facts = BeforeMerge {
        holds_base: true,
        gate: Some(gate(&head, GateOutcome::Passed)),
        holder: TaskStatus::Running,
        ..facts()
    };

    assert_eq!(before_merge_release(&facts, &fresh()), MergeStep::WaitHolder);
}

#[test]
fn a_release_made_on_an_earlier_base_is_reverted_although_the_branch_holds_the_base() {
    let facts = BeforeMerge {
        holds_base: true,
        ..facts()
    };
    let release = ReleaseFacts {
        fragment_in_head: false,
        pending_release: Some(commit('b')),
    };

    assert_eq!(
        before_merge_current_release(&facts, &release, false),
        MergeStep::RevertRelease
    );
}

#[test]
fn a_stale_release_waits_while_the_holder_works() {
    let facts = BeforeMerge {
        holds_base: true,
        holder: TaskStatus::Running,
        ..facts()
    };
    let release = ReleaseFacts {
        fragment_in_head: false,
        pending_release: Some(commit('b')),
    };

    assert_eq!(
        before_merge_current_release(&facts, &release, false),
        MergeStep::WaitHolder
    );
}

#[test]
fn a_stale_release_waits_while_the_tree_is_not_clean() {
    let facts = BeforeMerge {
        holds_base: true,
        tree_clean: false,
        ..facts()
    };
    let release = ReleaseFacts {
        fragment_in_head: false,
        pending_release: Some(commit('b')),
    };

    assert_eq!(
        before_merge_current_release(&facts, &release, false),
        MergeStep::WaitHolder
    );
}

#[test]
fn a_release_on_the_current_base_goes_on_as_before() {
    let head = commit('a');
    let release = ReleaseFacts {
        fragment_in_head: false,
        pending_release: Some(commit('b')),
    };
    let cases = [
        (
            BeforeMerge {
                holds_base: true,
                ..facts()
            },
            release.clone(),
        ),
        (
            BeforeMerge {
                holds_base: true,
                gate: Some(gate(&head, GateOutcome::Passed)),
                ..facts()
            },
            release.clone(),
        ),
        (
            BeforeMerge {
                holds_base: true,
                gate: Some(gate(
                    &head,
                    GateOutcome::Failed {
                        exit_code: std::num::NonZeroI32::new(1).expect("non-zero"),
                    },
                )),
                ..facts()
            },
            release,
        ),
        (
            BeforeMerge {
                holds_base: true,
                ..facts()
            },
            fresh(),
        ),
        (facts(), fresh()),
    ];

    for (case_facts, case_release) in cases {
        assert_eq!(
            before_merge_current_release(&case_facts, &case_release, true),
            before_merge_release(&case_facts, &case_release)
        );
    }
}
