//! Worker steps declared by the author of a task-list item.

use std::num::{NonZeroU16, NonZeroUsize};

use super::TaskList;
use crate::ids::ItemId;

/// A task-file step to be given to a worker by the harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerStepSpec {
    /// The number after `W`, from 1 to 65535.
    pub number: NonZeroU16,
    /// The work to perform, without the number.
    pub title: String,
    /// Repository-relative files named by the author.
    pub files: String,
    /// The command that checks the result; never `reviewer`.
    pub check: String,
    /// Earlier worker steps of this item that must finish first.
    pub after: Vec<NonZeroU16>,
}

/// A malformed worker-step block, with its physical task-list line.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {problem}")]
pub struct WorkerStepsError {
    /// The physical line of the whole task list, counted from 1.
    pub line: NonZeroUsize,
    /// The fault found at that line.
    #[source]
    pub problem: WorkerStepsProblem,
}

/// Why a worker-step block cannot be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkerStepsProblem {
    /// A step number has no title after it.
    #[error("worker step has no title")]
    NoTitle,
    /// A step does not start with `- W<n>` and a valid nonzero number.
    #[error("worker step must start with - W<n>, with n from 1 to 65535")]
    NotNumbered,
    /// A worker-step number occurs more than once.
    #[error("worker step number is repeated")]
    NumberTwice,
    /// A step has no nonempty `Files:` line.
    #[error("worker step needs Files:")]
    NoFiles,
    /// A step has no nonempty `Check:` line.
    #[error("worker step needs Check:")]
    NoCheck,
    /// A worker's check requires a reviewer rather than a machine.
    #[error("worker step Check: must not be reviewer")]
    ReviewerCheck,
    /// A dependency names no worker step in this item.
    #[error("After: names unknown worker step W{0}")]
    AfterUnknown(NonZeroU16),
    /// A dependency is not an earlier worker step.
    #[error("After: names worker step W{0}, which is not earlier")]
    AfterLater(NonZeroU16),
    /// A line is not a step or one of its supported fields.
    #[error("unknown line in Worker steps: block")]
    UnknownLine,
}

impl TaskList {
    /// Reads the item's `Worker steps:` block without making old task lists unreadable.
    ///
    /// Unknown item IDs and items without a block return an empty vector.
    ///
    /// # Errors
    /// Returns [`WorkerStepsError`] for malformed blocks, naming the physical line of the whole task list.
    pub fn worker_steps(&self, _id: ItemId) -> Result<Vec<WorkerStepSpec>, WorkerStepsError> {
        Err(WorkerStepsError {
            line: NonZeroUsize::MIN,
            problem: WorkerStepsProblem::NoTitle,
        })
    }
}

#[cfg(test)]
mod tests;
