//! The next step before merging an approved per-item pull request: merge the base into the branch, run the gate on
//! the result, and merge exactly the commit the gate passed, while the holder still works on its item.
//!
//! With one pull request per item, several approved pull requests of one repository can wait at once. Each was gated
//! on the base as it was, so merging them one after another can break `main` without a conflict. The daemon therefore
//! brings a pull request's branch up to date with the base and gates the result before it merges, and this module is
//! the pure decision of that order: [`before_merge`] reads the [`BeforeMerge`] facts and returns the [`MergeStep`].

use crate::state::{CommitId, GateOutcome, GateResult};
use crate::status::TaskStatus;

/// The facts the daemon knows about an approved per-item pull request when it decides on its next merge step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeforeMerge {
    /// Whether `origin/<base>` is already an ancestor of [`head`](Self::head): the branch holds the current base.
    pub holds_base: bool,
    /// The head of the pull request branch: what the gate must have run on for the merge to be allowed.
    pub head: CommitId,
    /// The result of the gate that ran on [`head`](Self::head), when the daemon has one, or `None` when the branch was
    /// never gated. A result recorded for another commit does not count either, so the gate runs again: a stale result
    /// can never be merged.
    pub gate: Option<GateResult>,
    /// The status of the task that holds the pull request.
    pub holder: TaskStatus,
    /// Whether the holder's worktree is clean: a merge of the base is not started over work in progress.
    pub tree_clean: bool,
    /// Whether the last merge of the base into the branch conflicted and was aborted.
    pub base_merge_conflicted: bool,
}

/// What the daemon does next for an approved per-item pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeStep {
    /// The branch holds the base and the gate passed at the head: merge exactly that commit.
    Merge,
    /// The branch does not hold the base: merge `origin/<base>` into it.
    UpdateBase,
    /// The branch holds the base but nothing gated the head yet: run the gate on it.
    StartGate,
    /// The holder is still working on its item, or its tree is not clean: wait and try again in a later look.
    WaitHolder,
    /// The last merge of the base conflicted: the conflict path takes over.
    Conflict,
    /// The gate failed on the head: send the holder back to fix the branch.
    GateFailed,
    /// The branch holds the base and carries the release fragment: the harness writes the release commit, and the gate
    /// runs on that commit. [`before_merge`] never returns it; [`before_merge_release`](super::release_merge::before_merge_release)
    /// does, for a repository with a release table.
    Release,
    /// The branch carries a release commit and the base moved after it: the harness undoes the release in a commit of
    /// its own before it merges the base. Only [`before_merge_release`](super::release_merge::before_merge_release)
    /// returns it.
    RevertRelease,
}

/// The next step for an approved per-item pull request, decided in this order.
///
/// The branch is brought up to date with the base first, one merge at a time: while the holder still works or its tree
/// is not clean nothing is touched; a conflict that a previous merge of the base left takes the conflict path; and
/// otherwise `origin/<base>` is merged into the branch. Once the branch holds the base, the head must be gated: no
/// gate at [`BeforeMerge::head`] starts one, a failed gate sends the holder back, and only a gate that passed on the
/// head is merged.
#[must_use]
pub fn before_merge(facts: &BeforeMerge) -> MergeStep {
    if !facts.holds_base {
        if facts.holder == TaskStatus::Running || !facts.tree_clean {
            return MergeStep::WaitHolder;
        }
        if facts.base_merge_conflicted {
            return MergeStep::Conflict;
        }
        return MergeStep::UpdateBase;
    }
    match &facts.gate {
        None => MergeStep::StartGate,
        Some(gate) if gate.head != facts.head => MergeStep::StartGate,
        Some(gate) if gate.outcome == GateOutcome::Passed => MergeStep::Merge,
        Some(_) => MergeStep::GateFailed,
    }
}

#[cfg(test)]
mod tests;
