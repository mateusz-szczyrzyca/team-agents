//! An item's `Produces:` directive and the unified task-list check [`check_like_run`].

use std::num::NonZeroUsize;

use crate::ids::ItemId;
use crate::repo_path::{InvalidRepoPath, RepoPath};

use super::{SuspectLine, TaskList, TaskListError, WorkerStepsError};

/// Longest accepted path in a `Produces:` line, in bytes.
pub const MAX_PRODUCED_PATH_BYTES: usize = 256;

/// A task list an item produces in the repository.
///
/// Always a valid relative [`RepoPath`] of at most [`MAX_PRODUCED_PATH_BYTES`] bytes ending in `.md` and not
/// reaching `AGENTS.md`, `CLAUDE.md` or `.github/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProducedList {
    /// Repository-relative path of the produced task list.
    path: RepoPath,
}

impl ProducedList {
    /// The repository-relative path of the produced task list.
    #[must_use]
    pub const fn path(&self) -> &RepoPath {
        &self.path
    }

    /// The path as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.path.as_str()
    }
}

/// Why an item's `Produces:` line cannot be accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProducedError {
    /// The item has more than one `Produces:` line.
    #[error("line {line}: an item may have only one Produces: line (first at line {first_line})")]
    Duplicate {
        /// The physical line of the second `Produces:` line.
        line: NonZeroUsize,
        /// The physical line of the first `Produces:` line.
        first_line: NonZeroUsize,
    },
    /// The `Produces:` line is not `Produces: <kind> <path>`.
    #[error("line {line}: Produces: must be `Produces: task-list <path>`")]
    Syntax {
        /// The physical line of the `Produces:` line.
        line: NonZeroUsize,
    },
    /// The kind after `Produces:` is not `task-list`.
    #[error("line {line}: unknown Produces: kind {kind:?} (expected `task-list`)")]
    UnknownKind {
        /// The physical line of the `Produces:` line.
        line: NonZeroUsize,
        /// The kind written on the line.
        kind: String,
    },
    /// The path is longer than [`MAX_PRODUCED_PATH_BYTES`].
    #[error("line {line}: produced path is {len} bytes (maximum {max})")]
    PathTooLong {
        /// The physical line of the `Produces:` line.
        line: NonZeroUsize,
        /// The path length in bytes.
        len: usize,
        /// The maximum allowed length in bytes.
        max: usize,
    },
    /// The path is not a valid relative repository path.
    #[error("line {line}: invalid produced path")]
    InvalidPath {
        /// The physical line of the `Produces:` line.
        line: NonZeroUsize,
        /// Why the path was refused.
        #[source]
        source: InvalidRepoPath,
    },
    /// The path does not end in `.md`.
    #[error("line {line}: produced task list path {path:?} must end in .md")]
    NotMarkdown {
        /// The physical line of the `Produces:` line.
        line: NonZeroUsize,
        /// The refused path.
        path: String,
    },
    /// The path reaches `AGENTS.md`, `CLAUDE.md` or `.github/`.
    #[error("line {line}: produced path {path:?} must not reach AGENTS.md, CLAUDE.md or .github/")]
    ProtectedPath {
        /// The physical line of the `Produces:` line.
        line: NonZeroUsize,
        /// The refused path.
        path: String,
    },
}

impl ProducedError {
    /// The physical line in the task list where the fault occurred, counted from 1.
    #[must_use]
    pub const fn line(&self) -> NonZeroUsize {
        match self {
            Self::Duplicate { line, .. }
            | Self::Syntax { line }
            | Self::UnknownKind { line, .. }
            | Self::PathTooLong { line, .. }
            | Self::InvalidPath { line, .. }
            | Self::NotMarkdown { line, .. }
            | Self::ProtectedPath { line, .. } => *line,
        }
    }
}

/// Why a task list fails the checks `agent run` applies before starting a team.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ListCheckError {
    /// The text does not parse as a task list.
    #[error("the task is not a valid task list")]
    Parse(#[from] TaskListError),
    /// The task list has lines that look like items but are read as text.
    #[error(
        "the task list has lines that look like items but are not items:\n{rows}\nAn item is `[ ] N.M Title` at column 0 under a feature `N. Title`. Write it so, or indent the line to keep it as text.",
        rows = suspect_rows(.0)
    )]
    SuspectItems(Vec<SuspectLine>),
    /// An item's `Worker steps:` block is malformed.
    #[error(transparent)]
    WorkerSteps(#[from] WorkerStepsError),
    /// An item's `Produces:` line is invalid.
    #[error(transparent)]
    Produced(#[from] ProducedError),
}

/// Formats suspect lines as `  line N: TEXT` rows for [`ListCheckError::SuspectItems`].
fn suspect_rows(lines: &[SuspectLine]) -> String {
    lines
        .iter()
        .map(|suspect| format!("  line {}: {}", suspect.line, suspect.text))
        .collect::<Vec<_>>()
        .join("\n")
}

impl TaskList {
    /// Validates and returns the task list declared by an item's `Produces:` line, if any.
    ///
    /// Unknown item IDs and items without a `Produces:` line return `Ok(None)`.
    ///
    /// # Errors
    /// [`ProducedError`] when the item has more than one `Produces:` line, an unknown kind, or a path outside
    /// the allowed rules.
    pub fn produced(&self, _id: ItemId) -> Result<Option<ProducedList>, ProducedError> {
        let _ = self;
        Ok(None)
    }
}

/// Checks `text` with every rule `agent run` applies before starting a team: parsing, suspect item lines,
/// every item's `Worker steps:` block, and every item's `Produces:` line.
///
/// # Errors
/// [`ListCheckError`] for the first check that refuses the text.
pub fn check_like_run(_text: &str) -> Result<TaskList, ListCheckError> {
    Err(ListCheckError::Produced(ProducedError::Syntax {
        line: NonZeroUsize::MIN,
    }))
}

#[cfg(test)]
mod tests;
