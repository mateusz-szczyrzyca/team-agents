//! The decision behind `agent _board_done_check`: whether the result of a board item may be submitted, which it may
//! once a gate passed at the last commit of the submitter's worktree.
//!
//! The bus asks the command at `board_done`; the command reads the task's recorded gate and what git says about the
//! worktree, and asks [`board_done_verdict`] here. Nothing in this module does I/O.

use crate::state::CommitId;
use crate::state::{GateRecord, GateTree};

/// How many digits of a commit ID the message of a no shows.
const SHORT_COMMIT_LEN: usize = 7;

/// What git says about the worktree of the task whose result is submitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Worktree {
    /// The task has no worktree of its own code: a reviewer or an investigator.
    None,
    /// The worktree has a commit out.
    Out {
        /// The commit the worktree has out.
        head: CommitId,
        /// Whether the tree holds exactly that commit.
        tree: GateTree,
    },
}

/// The answer to a `board_done`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The result may be submitted.
    Yes,
    /// No gate passed at the last commit of the worktree.
    No {
        /// The commit the worktree has out.
        head: CommitId,
    },
}

impl Verdict {
    /// The line the submitter is told when the answer is no: what is missing and what to do; empty for a yes.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Yes => String::new(),
            Self::No { head } => {
                let short: String = head.as_str().chars().take(SHORT_COMMIT_LEN).collect();
                format!("no gate passed at {short}: run agent gate in your worktree, then board_done again")
            }
        }
    }
}

/// Whether the result of a task may be submitted: its worktree is `worktree` and its last recorded gate is `gate`.
#[must_use]
pub fn board_done_verdict(worktree: &Worktree, gate: Option<&GateRecord>) -> Verdict {
    match worktree {
        Worktree::None => Verdict::Yes,
        Worktree::Out { head, tree } => {
            let passed_here = *tree == GateTree::Clean
                && gate.is_some_and(|record| record.counts_as_pass() && record.result.head == *head);
            if passed_here {
                Verdict::Yes
            } else {
                Verdict::No { head: head.clone() }
            }
        }
    }
}

#[cfg(test)]
mod tests;
