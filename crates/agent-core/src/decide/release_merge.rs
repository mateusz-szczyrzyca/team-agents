//! The next merge step of an approved per-item pull request in a repository that has a `[repos.NAME.release]` table.
//!
//! The harness owns the versions and the `WhatsNew` file of such a repository: before the merge gate it writes a release
//! commit, and when the base moved after that commit it undoes the commit before it merges the base. This module adds
//! those two steps to the order of [`before_merge`].

use crate::decide::before_merge::{BeforeMerge, MergeStep, before_merge};
use crate::state::CommitId;
use crate::status::TaskStatus;

/// What the daemon knows about the release of an approved pull request's branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseFacts {
    /// Whether the head of the branch still carries the release fragment: the release is not written yet.
    pub fragment_in_head: bool,
    /// The release commit of the branch that is still in force (see
    /// [`pending_release`](super::release_commits::pending_release)), or `None` when the branch has none.
    pub pending_release: Option<CommitId>,
}

/// The next step for an approved per-item pull request in a repository with a release table.
///
/// It is the order of [`before_merge`] with two additions. A branch that has to take the base first undoes a release
/// commit that is in force (`RevertRelease`) before the base is merged, because the base changed the versions the
/// release raised. A branch that holds the base and still carries the fragment gets its release commit (`Release`)
/// before the gate, also when the head already passed a gate: that gate did not see the release. It waits while the holder works or its tree is not clean, as a base merge does.
#[must_use]
pub fn before_merge_release(facts: &BeforeMerge, release: &ReleaseFacts) -> MergeStep {
    let step = before_merge(facts);
    let may_write = facts.holder != TaskStatus::Running && facts.tree_clean;
    match step {
        MergeStep::UpdateBase if release.pending_release.is_some() => MergeStep::RevertRelease,
        MergeStep::StartGate | MergeStep::Merge if release.fragment_in_head && !may_write => MergeStep::WaitHolder,
        MergeStep::StartGate | MergeStep::Merge if release.fragment_in_head => MergeStep::Release,
        step => step,
    }
}

/// The next step for an approved per-item pull request in a repository with a release table, accounting for whether a
/// pending release commit was made on the branch's current base.
///
/// When the branch already holds the current base and carries a pending release made on an earlier base
/// (`!release_on_base`), the harness waits while the holder works or the tree is dirty and otherwise reverts the stale
/// release (`RevertRelease`). In every other case this matches [`before_merge_release`].
#[must_use]
pub fn before_merge_current_release(facts: &BeforeMerge, release: &ReleaseFacts, release_on_base: bool) -> MergeStep {
    if facts.holds_base && release.pending_release.is_some() && !release_on_base {
        let may_write = facts.holder != TaskStatus::Running && facts.tree_clean;
        return if may_write {
            MergeStep::RevertRelease
        } else {
            MergeStep::WaitHolder
        };
    }
    before_merge_release(facts, release)
}

#[cfg(test)]
mod tests;
