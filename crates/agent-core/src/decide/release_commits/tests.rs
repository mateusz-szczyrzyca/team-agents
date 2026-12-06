//! The subjects of the harness's release commits and the release commit of a branch that is still in force.

use std::num::NonZeroU32;
use std::str::FromStr;

use super::*;

/// The pull request `number`.
fn pr(number: u32) -> PrNumber {
    PrNumber::new(NonZeroU32::new(number).expect("a non-zero number"))
}

/// A commit ID of forty copies of `digit`.
fn commit(digit: char) -> CommitId {
    CommitId::from_str(&digit.to_string().repeat(40)).expect("a valid commit id")
}

/// The crate `tag` at `major.minor.patch`.
fn released(tag: &str, (major, minor, patch): (u64, u64, u64)) -> ReleasedCrate {
    ReleasedCrate {
        tag: tag.to_owned(),
        version: CrateVersion { major, minor, patch },
    }
}

#[test]
fn the_release_subject_names_the_crates_with_their_new_versions_and_the_pull_request() {
    let crates = [released("agent", (0, 225, 0)), released("agent-runtime", (0, 172, 0))];

    assert_eq!(
        release_subject(&crates, pr(582)),
        "Release agent 0.225.0, agent-runtime 0.172.0 for #582"
    );
}

#[test]
fn the_revert_subject_names_the_pull_request() {
    assert_eq!(revert_subject(pr(582)), "Revert the release for #582");
}

#[test]
fn a_release_subject_is_read_back_as_a_release_of_its_pull_request() {
    let subject = release_subject(&[released("agent-core", (1, 2, 0))], pr(7));

    assert_eq!(
        release_commit_kind(&subject),
        Some(ReleaseCommit::Release { pr: pr(7) })
    );
}

#[test]
fn a_revert_subject_is_read_back_as_a_revert_of_its_pull_request() {
    assert_eq!(
        release_commit_kind(&revert_subject(pr(7))),
        Some(ReleaseCommit::Revert { pr: pr(7) })
    );
}

#[test]
fn other_subjects_are_not_release_commits() {
    for subject in [
        "",
        "Release the kraken",
        "Release agent for #7",
        "Release agent 0.1 for #7",
        "Release agent 0.1.0 for #0",
        "Release agent 0.1.0 for #x",
        "Release agent 0.1.0 for #7 and more",
        "Release agent 0.1.0, for #7",
        "Revert the release for #",
        "Revert the release for #7 today",
        "Merge main into the branch",
    ] {
        assert_eq!(release_commit_kind(subject), None, "{subject:?}");
    }
}

#[test]
fn a_branch_without_a_release_commit_has_none_in_force() {
    assert_eq!(pending_release(&[]), None);
}

#[test]
fn the_last_release_commit_is_in_force() {
    let commits = [
        (commit('1'), ReleaseCommit::Release { pr: pr(7) }),
        (commit('2'), ReleaseCommit::Revert { pr: pr(7) }),
        (commit('3'), ReleaseCommit::Release { pr: pr(7) }),
    ];

    assert_eq!(pending_release(&commits), Some(&commit('3')));
}

#[test]
fn a_reverted_release_commit_is_not_in_force() {
    let commits = [
        (commit('1'), ReleaseCommit::Release { pr: pr(7) }),
        (commit('2'), ReleaseCommit::Revert { pr: pr(7) }),
    ];

    assert_eq!(pending_release(&commits), None);
}
