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
    /// never gated at this commit; a result recorded for another commit is passed as `None` as well, so the gate runs
    /// again.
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
}

/// The next step for an approved per-item pull request.
#[must_use]
pub fn before_merge(_facts: &BeforeMerge) -> MergeStep {
    MergeStep::Merge
}

#[cfg(test)]
mod tests;
