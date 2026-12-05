//! The commits after a reviewed head: only base merges keep an approval valid.

use std::str::FromStr;

use super::*;

/// A commit ID of forty copies of `digit`.
fn commit(digit: char) -> CommitId {
    CommitId::from_str(&digit.to_string().repeat(40)).expect("a valid commit id")
}

/// A commit with `parents`, standing for the commit `digit`.
fn with_parents(digit: char, parents: &[char]) -> BranchCommit {
    BranchCommit {
        commit: commit(digit),
        parents: parents.iter().map(|parent| commit(*parent)).collect(),
    }
}

/// The base commits of the tests: `base_contains` accepts exactly these second parents.
fn base_contains(id: &CommitId) -> bool {
    [commit('5'), commit('6')].contains(id)
}

#[test]
fn no_commit_after_the_reviewed_head_is_only_base_merges() {
    assert_eq!(
        after_review(&commit('1'), &[], base_contains),
        AfterReview::OnlyBaseMerges
    );
}

#[test]
fn one_base_merge_on_the_reviewed_head_is_accepted() {
    let commits = [with_parents('2', &['1', '5'])];

    assert_eq!(
        after_review(&commit('1'), &commits, base_contains),
        AfterReview::OnlyBaseMerges
    );
}

#[test]
fn base_merges_chained_on_each_other_are_accepted() {
    let commits = [with_parents('2', &['1', '5']), with_parents('3', &['2', '6'])];

    assert_eq!(
        after_review(&commit('1'), &commits, base_contains),
        AfterReview::OnlyBaseMerges
    );
}

#[test]
fn a_plain_commit_after_the_reviewed_head_is_foreign() {
    let commits = [with_parents('4', &['1'])];

    assert_eq!(
        after_review(&commit('1'), &commits, base_contains),
        AfterReview::Foreign { commit: commit('4') }
    );
}

#[test]
fn a_merge_whose_second_parent_is_not_in_the_base_is_foreign() {
    let commits = [with_parents('2', &['1', '7'])];

    assert_eq!(
        after_review(&commit('1'), &commits, base_contains),
        AfterReview::Foreign { commit: commit('2') }
    );
}

#[test]
fn a_merge_whose_first_parent_is_not_the_earlier_head_is_foreign() {
    let commits = [with_parents('2', &['7', '5'])];

    assert_eq!(
        after_review(&commit('1'), &commits, base_contains),
        AfterReview::Foreign { commit: commit('2') }
    );
}

#[test]
fn a_holder_commit_before_a_base_merge_is_reported_first() {
    let commits = [with_parents('4', &['1']), with_parents('2', &['4', '5'])];

    assert_eq!(
        after_review(&commit('1'), &commits, base_contains),
        AfterReview::Foreign { commit: commit('4') }
    );
}

#[test]
fn a_base_merge_that_carries_a_change_of_its_own_is_foreign() {
    let commits = [with_parents('2', &['1', '5']), with_parents('3', &['2', '6'])];
    let clean = |merge: &BranchCommit| merge.commit != commit('3');

    assert_eq!(
        after_review_clean(&commit('1'), &commits, base_contains, clean),
        AfterReview::Foreign { commit: commit('3') }
    );
}

#[test]
fn clean_base_merges_are_accepted_by_the_clean_check() {
    let commits = [with_parents('2', &['1', '5']), with_parents('3', &['2', '6'])];

    assert_eq!(
        after_review_clean(&commit('1'), &commits, base_contains, |_| true),
        AfterReview::OnlyBaseMerges
    );
}

#[test]
fn a_plain_commit_is_foreign_before_the_clean_check_is_asked() {
    let commits = [with_parents('2', &['1'])];

    assert_eq!(
        after_review_clean(&commit('1'), &commits, base_contains, |_| unreachable!("a plain commit is not a merge")),
        AfterReview::Foreign { commit: commit('2') }
    );
}
