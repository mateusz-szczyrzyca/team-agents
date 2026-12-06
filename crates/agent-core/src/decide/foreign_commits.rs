//! The commits a per-item pull request got after the head its reviewers approved. Only the harness's own merges of the
//! base keep an approval valid: any other commit means the holder changed the branch after the review, and the item
//! goes back to review.
//!
//! [`after_review`] is the pure decision: it reads the commits after the reviewed head, oldest first, with their
//! parents, and says whether each one is a base merge made by the harness.

use crate::state::CommitId;

/// A commit of a pull request branch with its parents, as git lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchCommit {
    /// The commit itself.
    pub commit: CommitId,
    /// The parents in git's order: the first parent is the commit the change was made on.
    pub parents: Vec<CommitId>,
}

/// What the commits after the reviewed head are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterReview {
    /// Every commit after the reviewed head is a merge of the base into the branch: the approval stays valid.
    OnlyBaseMerges,
    /// A commit that is not a base merge: the item goes back to review.
    Foreign {
        /// The first commit, in order, that is not a base merge.
        commit: CommitId,
    },
}

/// Decides whether the commits after `reviewed`, oldest first in `commits`, are only base merges made on top of each
/// other. A commit is a base merge when it has exactly two parents, its first parent is the commit before it (or
/// `reviewed` for the first one), and its second parent is a base commit, as `base_contains` tells.
///
/// An empty list is [`AfterReview::OnlyBaseMerges`]: the head is still the one that was reviewed.
#[must_use]
pub fn after_review(
    reviewed: &CommitId,
    commits: &[BranchCommit],
    base_contains: impl Fn(&CommitId) -> bool,
) -> AfterReview {
    after_review_clean(reviewed, commits, base_contains, |_| true)
}

/// Like [`after_review`], and a base merge must also be clean as `is_clean` says of it: a merge that carries a change of
/// its own, a conflict resolution or an edited file, was not made by the harness and was not reviewed.
#[must_use]
pub fn after_review_clean(
    reviewed: &CommitId,
    commits: &[BranchCommit],
    base_contains: impl Fn(&CommitId) -> bool,
    is_clean: impl Fn(&BranchCommit) -> bool,
) -> AfterReview {
    after_review_released(reviewed, commits, base_contains, is_clean, |_| false)
}

/// Like [`after_review_clean`], and a commit with one parent, the commit before it, is also accepted when `is_release`
/// says it is a commit the harness made for the release (its release commit or the revert of it): the holder did not
/// make it and the reviewers need not see it.
#[must_use]
pub fn after_review_released(
    reviewed: &CommitId,
    commits: &[BranchCommit],
    base_contains: impl Fn(&CommitId) -> bool,
    is_clean: impl Fn(&BranchCommit) -> bool,
    is_release: impl Fn(&BranchCommit) -> bool,
) -> AfterReview {
    let mut earlier = reviewed;
    for branch_commit in commits {
        let is_base_merge = matches!(
            branch_commit.parents.as_slice(),
            [first, second] if first == earlier && base_contains(second)
        ) && is_clean(branch_commit);
        let is_release_commit = matches!(
            branch_commit.parents.as_slice(),
            [first] if first == earlier
        ) && is_release(branch_commit);
        if !is_base_merge && !is_release_commit {
            return AfterReview::Foreign {
                commit: branch_commit.commit.clone(),
            };
        }
        earlier = &branch_commit.commit;
    }
    AfterReview::OnlyBaseMerges
}

#[cfg(test)]
mod tests;
