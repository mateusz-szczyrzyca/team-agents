//! Worker steps declared by the author of a task-list item.

use std::collections::{HashMap, HashSet};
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
    pub fn worker_steps(&self, id: ItemId) -> Result<Vec<WorkerStepSpec>, WorkerStepsError> {
        let Some(lines) = self.worker_step_lines.get(&id) else {
            return Ok(Vec::new());
        };
        read_steps(lines)
    }
}

/// Keeps physical lines only for items that declare a block; trailing blanks do not affect list equality.
pub(super) fn source_lines(body: &[(NonZeroUsize, &str)]) -> Option<Vec<(NonZeroUsize, String)>> {
    let base = body
        .iter()
        .find(|(_, text)| !text.trim().is_empty())
        .map_or(0, |(_, text)| super::indentation(text));
    if !body
        .iter()
        .take_while(|(_, text)| super::label_of(text, base).is_none())
        .any(|(_, text)| super::indentation(text) == base && text.trim() == "Worker steps:")
    {
        return None;
    }
    let end = body.iter().rposition(|(_, text)| !text.trim().is_empty())?;
    Some(
        body.iter()
            .take(end.saturating_add(1))
            .map(|(line, text)| (*line, (*text).to_owned()))
            .collect(),
    )
}

/// A step while its required fields and dependency source line are being collected.
#[derive(Debug)]
struct OpenStep {
    /// The physical line of the step heading, used for missing-field errors.
    line: NonZeroUsize,
    /// The valid number read from the heading.
    number: NonZeroU16,
    /// The nonempty title read from the heading.
    title: String,
    /// The nonempty files field, once supplied.
    files: Option<String>,
    /// The nonempty machine check, once supplied.
    check: Option<String>,
    /// Dependencies together with the physical line that declares them.
    after: Option<(NonZeroUsize, Vec<NonZeroU16>)>,
}

/// A complete step with the source position needed to resolve its dependencies.
#[derive(Debug)]
struct FinishedStep {
    /// The specification with every required field present.
    spec: WorkerStepSpec,
    /// The physical line of its optional dependency declaration.
    after_line: Option<NonZeroUsize>,
}

impl OpenStep {
    /// Reads a numbered step heading at the block's step indentation.
    fn new(line: NonZeroUsize, text: &str) -> Result<Self, WorkerStepsError> {
        let heading = text
            .strip_prefix("- ")
            .ok_or_else(|| fault(line, WorkerStepsProblem::NotNumbered))?
            .trim();
        let (token, title) = heading
            .split_once(char::is_whitespace)
            .map_or((heading, ""), |(token, title)| (token, title.trim()));
        let number = worker_number(token).ok_or_else(|| fault(line, WorkerStepsProblem::NotNumbered))?;
        if title.is_empty() {
            return Err(fault(line, WorkerStepsProblem::NoTitle));
        }
        Ok(Self {
            line,
            number,
            title: title.to_owned(),
            files: None,
            check: None,
            after: None,
        })
    }

    /// Records a field once and refuses prose within a worker step.
    fn field(&mut self, line: NonZeroUsize, text: &str) -> Result<(), WorkerStepsError> {
        if let Some(files) = text.strip_prefix("Files:") {
            if self.files.is_some() {
                return Err(fault(line, WorkerStepsProblem::UnknownLine));
            }
            if files.trim().is_empty() {
                return Err(fault(line, WorkerStepsProblem::NoFiles));
            }
            self.files = Some(files.trim().to_owned());
        } else if let Some(check) = text.strip_prefix("Check:") {
            if self.check.is_some() {
                return Err(fault(line, WorkerStepsProblem::UnknownLine));
            }
            if check.trim().is_empty() {
                return Err(fault(line, WorkerStepsProblem::NoCheck));
            }
            if check.trim() == "reviewer" {
                return Err(fault(line, WorkerStepsProblem::ReviewerCheck));
            }
            self.check = Some(check.trim().to_owned());
        } else if let Some(after) = text.strip_prefix("After:") {
            if self.after.is_some() {
                return Err(fault(line, WorkerStepsProblem::UnknownLine));
            }
            let numbers = after
                .split(',')
                .map(|token| worker_number(token.trim()).ok_or_else(|| fault(line, WorkerStepsProblem::UnknownLine)))
                .collect::<Result<_, _>>()?;
            self.after = Some((line, numbers));
        } else {
            return Err(fault(line, WorkerStepsProblem::UnknownLine));
        }
        Ok(())
    }

    /// Checks required fields before the step is added to the block.
    fn finish(self) -> Result<FinishedStep, WorkerStepsError> {
        let files = self
            .files
            .ok_or_else(|| fault(self.line, WorkerStepsProblem::NoFiles))?;
        let check = self
            .check
            .ok_or_else(|| fault(self.line, WorkerStepsProblem::NoCheck))?;
        let (after_line, after) = match self.after {
            Some((line, numbers)) => (Some(line), numbers),
            None => (None, Vec::new()),
        };
        Ok(FinishedStep {
            spec: WorkerStepSpec {
                number: self.number,
                title: self.title,
                files,
                check,
                after,
            },
            after_line,
        })
    }
}

/// Parses the bounded numeric token directly, with no lossy conversion or discarded parse error.
fn worker_number(token: &str) -> Option<NonZeroU16> {
    let digits = token.strip_prefix('W')?;
    if digits.is_empty() || digits.starts_with('0') {
        return None;
    }
    let value = digits.bytes().try_fold(0_u16, |number, digit| {
        if !digit.is_ascii_digit() {
            return None;
        }
        number.checked_mul(10)?.checked_add(u16::from(digit.checked_sub(b'0')?))
    })?;
    NonZeroU16::new(value)
}

/// Creates the public error at the physical source line.
fn fault(line: NonZeroUsize, problem: WorkerStepsProblem) -> WorkerStepsError {
    WorkerStepsError { line, problem }
}

/// Reads one block, stopping before less-indented text or an item label and keeping dependency source lines.
fn read_steps(lines: &[(NonZeroUsize, String)]) -> Result<Vec<WorkerStepSpec>, WorkerStepsError> {
    let base = lines
        .iter()
        .find(|(_, text)| !text.trim().is_empty())
        .map_or(0, |(_, text)| super::indentation(text));
    let mut lines = lines.iter().peekable();
    let mut steps = Vec::new();
    let mut seen = HashSet::new();
    let mut block_seen = false;
    while let Some((line, text)) = lines.next() {
        if super::label_of(text, base).is_some() {
            break;
        }
        if super::indentation(text) != base || text.trim() != "Worker steps:" {
            continue;
        }
        if block_seen {
            return Err(fault(*line, WorkerStepsProblem::UnknownLine));
        }
        block_seen = true;
        while lines.peek().is_some_and(|(_, text)| text.trim().is_empty()) {
            lines.next();
        }
        let Some((first_line, first)) = lines.peek() else {
            return Err(fault(*line, WorkerStepsProblem::NotNumbered));
        };
        let indent = super::indentation(first);
        if indent < base {
            return Err(fault(*first_line, WorkerStepsProblem::NotNumbered));
        }
        let mut open: Option<OpenStep> = None;
        while let Some((line, text)) = lines.peek() {
            if (!text.trim().is_empty() && super::indentation(text) < indent)
                || super::label_of(text, base).is_some()
                || (super::indentation(text) == base && text.trim().starts_with(super::SHARE_PREFIX))
            {
                break;
            }
            let line = *line;
            let text = text.as_str();
            lines.next();
            if text.trim().is_empty() {
                continue;
            }
            if super::indentation(text) == indent {
                if let Some(step) = open.take() {
                    steps.push(step.finish()?);
                }
                let step = OpenStep::new(line, text.trim())?;
                if !seen.insert(step.number) {
                    return Err(fault(line, WorkerStepsProblem::NumberTwice));
                }
                open = Some(step);
            } else {
                open.as_mut()
                    .ok_or_else(|| fault(line, WorkerStepsProblem::UnknownLine))?
                    .field(line, text.trim())?;
            }
        }
        if let Some(step) = open {
            steps.push(step.finish()?);
        }
        if steps.is_empty() {
            return Err(fault(*line, WorkerStepsProblem::NotNumbered));
        }
    }
    check_dependencies(&steps)?;
    Ok(steps.into_iter().map(|step| step.spec).collect())
}

/// Resolves dependency names after all steps are known so unknown and later names stay distinct.
fn check_dependencies(steps: &[FinishedStep]) -> Result<(), WorkerStepsError> {
    let positions: HashMap<_, _> = steps
        .iter()
        .enumerate()
        .map(|(index, step)| (step.spec.number, index))
        .collect();
    for (index, step) in steps.iter().enumerate() {
        if let Some(line) = step.after_line {
            for number in &step.spec.after {
                let position = positions
                    .get(number)
                    .ok_or_else(|| fault(line, WorkerStepsProblem::AfterUnknown(*number)))?;
                if *position >= index || *number >= step.spec.number {
                    return Err(fault(line, WorkerStepsProblem::AfterLater(*number)));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod edge_tests;
