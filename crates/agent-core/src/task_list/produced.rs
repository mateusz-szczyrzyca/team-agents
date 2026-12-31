//! An item's `Produces:` directive and the unified task-list check [`check_like_run`].

use std::num::NonZeroUsize;

use crate::ids::ItemId;
use crate::repo_path::{InvalidRepoPath, RepoPath};

use super::{SuspectLine, TaskList, TaskListError, WorkerStepsError};

/// Longest accepted path in a `Produces:` line, in bytes.
pub const MAX_PRODUCED_PATH_BYTES: usize = 256;

/// The label of a produced-artifact line inside an item body.
const PRODUCES_PREFIX: &str = "Produces:";

/// The only supported kind after `Produces:`.
const PRODUCES_KIND_TASK_LIST: &str = "task-list";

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

/// Formats suspect lines as `  line N: TEXT` rows for [`ListCheckError::SuspectItems`] and callers.
#[must_use]
pub fn suspect_rows(lines: &[SuspectLine]) -> String {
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
    pub fn produced(&self, id: ItemId) -> Result<Option<ProducedList>, ProducedError> {
        let Some(lines) = self.produced_lines.get(&id) else {
            return Ok(None);
        };
        let Some((first_line, first_text)) = lines.first() else {
            return Ok(None);
        };
        let produced = parse_produced(*first_line, first_text)?;
        if let Some((second_line, _)) = lines.get(1) {
            return Err(ProducedError::Duplicate {
                line: *second_line,
                first_line: *first_line,
            });
        }
        Ok(Some(produced))
    }
}

/// Checks `text` with every rule `agent run` applies before starting a team: parsing, suspect item lines,
/// every item's `Worker steps:` block, and every item's `Produces:` line.
///
/// # Errors
/// [`ListCheckError`] for the first check that refuses the text.
pub fn check_like_run(text: &str) -> Result<TaskList, ListCheckError> {
    let list = TaskList::parse(text)?;
    let suspect = super::suspect_item_lines(text);
    if !suspect.is_empty() {
        return Err(ListCheckError::SuspectItems(suspect));
    }
    for item in list.items() {
        list.worker_steps(item.id)?;
        list.produced(item.id)?;
    }
    Ok(list)
}

/// Collects raw `Produces:` lines from an item body without validating them so old stored lists still load.
pub(super) fn collect_lines(body: &[(NonZeroUsize, &str)]) -> Vec<(NonZeroUsize, String)> {
    body.iter()
        .filter_map(|(line, text)| {
            text.trim()
                .strip_prefix(PRODUCES_PREFIX)
                .map(|rest| (*line, rest.trim().to_owned()))
        })
        .collect()
}

/// Parses and validates a single `Produces:` line value.
fn parse_produced(line: NonZeroUsize, text: &str) -> Result<ProducedList, ProducedError> {
    let mut parts = text.split_whitespace();
    let Some(kind) = parts.next() else {
        return Err(ProducedError::Syntax { line });
    };
    if kind != PRODUCES_KIND_TASK_LIST {
        return Err(ProducedError::UnknownKind {
            line,
            kind: kind.to_owned(),
        });
    }
    let Some(raw_path) = parts.next() else {
        return Err(ProducedError::Syntax { line });
    };
    if parts.next().is_some() {
        return Err(ProducedError::Syntax { line });
    }
    if raw_path.len() > MAX_PRODUCED_PATH_BYTES {
        return Err(ProducedError::PathTooLong {
            line,
            len: raw_path.len(),
            max: MAX_PRODUCED_PATH_BYTES,
        });
    }
    let path: RepoPath = raw_path
        .parse()
        .map_err(|source| ProducedError::InvalidPath { line, source })?;
    if path.extension() != Some("md") {
        return Err(ProducedError::NotMarkdown {
            line,
            path: raw_path.to_owned(),
        });
    }
    if is_protected_path(&path) {
        return Err(ProducedError::ProtectedPath {
            line,
            path: raw_path.to_owned(),
        });
    }
    Ok(ProducedList { path })
}

/// Whether `path` reaches `AGENTS.md`, `CLAUDE.md` or `.github/`, reusing [`crate::task_allowance::TaskAllowance::parse`].
fn is_protected_path(path: &RepoPath) -> bool {
    let reaches_github = path.as_str().split('/').next() == Some(".github");
    let reaches_rule_file = matches!(path.file_name(), "AGENTS.md" | "CLAUDE.md");
    let refused_by_allowance = matches!(
        crate::task_allowance::TaskAllowance::parse(path.as_str()),
        Err(crate::task_allowance::AllowanceError::Rules)
    );
    reaches_github || reaches_rule_file || refused_by_allowance
}

#[cfg(test)]
mod tests;
