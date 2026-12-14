//! Setting aside stray questions files before the harness writes its own question at the same number.

use std::io;
use std::num::NonZeroU32;
use std::path::PathBuf;

use agent_core::ids::TaskId;
use agent_core::state::Timestamp;
use agent_runtime::history::log_decision;
use agent_runtime::store::Home;
use agent_runtime::text_file::{ReplaceError, replace_text_file};

/// The label of a verdict, as the questions file writes it; the copy of a run's questions keeps it empty.
const VERDICT_LABEL: &str = "**Verdict:**";

/// The marker that says a questions file is answered, as the human writes it on its last line.
const ANSWERED_MARKER: &str = "**ANSWERED**";

/// Why the records directory of a task, where the questions the human answers are kept, could not be made.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RecordsDirectoryError {
    /// The records directory of the task cannot be created.
    #[error("cannot create the records directory {path:?}")]
    Create {
        /// The directory that could not be created.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
}

/// Why the records of a task, where the questions the human answers are kept, could not be written.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RecordsError {
    /// The records directory of the task cannot be made.
    #[error("cannot prepare the records of the questions")]
    Directory {
        /// Why the directory could not be made.
        source: RecordsDirectoryError,
    },
    /// A questions file left by an earlier daemon in the task's directory cannot be moved into the records.
    #[error("cannot move the questions file {from:?} to {to:?}")]
    Move {
        /// The file in the task's directory.
        from: PathBuf,
        /// The file in the records.
        to: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The copy of the questions in the records cannot be written.
    #[error("cannot write the questions file {path:?} in the records")]
    Write {
        /// The questions file in the records.
        path: PathBuf,
        /// Why the text could not be put in place of the file.
        source: ReplaceError,
    },
}

/// Makes the records directory of `task`, which keeps the questions the human answers out of the runs' reach.
///
/// # Errors
/// [`RecordsDirectoryError::Create`] when the directory cannot be created.
pub(super) async fn ensure_records(home: &Home, task: &TaskId) -> Result<(), RecordsDirectoryError> {
    let directory = home.records_dir(task);
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|source| RecordsDirectoryError::Create { path: directory, source })
}

/// Moves the open questions number `number` of `task` that an earlier daemon left in the task's directory, with their
/// markers, into the records, where the human answers them from now on. A file that is not there, or whose target
/// already exists, is left as it is: a link that is made only when the target is free never replaces a file.
///
/// # Errors
/// [`RecordsError`] when the records directory cannot be made or a file cannot be moved.
pub(super) async fn move_to_records(home: &Home, task: &TaskId, number: NonZeroU32) -> Result<(), RecordsError> {
    ensure_records(home, task)
        .await
        .map_err(|source| RecordsError::Directory { source })?;
    let names = [
        format!("questions-{number}.md"),
        format!("questions-{number}.asked.md"),
        format!("questions-{number}.checked-since"),
        format!("questions-{number}.run-judged"),
    ];
    for name in names {
        let from = home.task_dir(task).join(&name);
        let to = home.records_dir(task).join(&name);
        match tokio::fs::hard_link(&from, &to).await {
            Ok(()) => {}
            // Nothing to move, or the records already hold the file: the file in the task's directory is not touched.
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists) => continue,
            Err(source) => return Err(RecordsError::Move { from, to, source }),
        }
        tokio::fs::remove_file(&from)
            .await
            .map_err(|source| RecordsError::Move { from, to, source })?;
    }
    Ok(())
}

/// Puts the questions a run wrote, with the text `text` of its file, into the records of `task` as the questions file
/// number `number`. The run's own file is left where the run wrote it.
///
/// # Errors
/// [`RecordsError`] when the records directory or the copy cannot be written.
pub(super) async fn take_run_file(
    home: &Home,
    task: &TaskId,
    number: NonZeroU32,
    text: &str,
    mode: u32,
) -> Result<(), RecordsError> {
    ensure_records(home, task)
        .await
        .map_err(|source| RecordsError::Directory { source })?;
    let path = home.questions_file(task, number);
    replace_text_file(&path, text, mode)
        .await
        .map_err(|source| RecordsError::Write { path, source })
}

/// The text of a questions file as a run wrote it, without the answers the run put in it, and whether any were taken
/// out. A run's `**Verdict:**` is emptied with the lines that continue it, and its `**ANSWERED**` marker is dropped: the
/// copy the human answers starts unanswered, whatever the run wrote.
pub(super) fn without_run_answers(text: &str) -> (String, bool) {
    let mut copy = String::with_capacity(text.len());
    let mut taken = false;
    // Whether the lines being read are the body of a verdict, which runs until a blank line or the next label.
    let mut in_verdict = false;
    for piece in text.split_inclusive('\n') {
        let body = piece.trim_end_matches(['\n', '\r']);
        let ending = &piece[body.len()..];
        let trimmed = body.trim();
        if trimmed == ANSWERED_MARKER {
            taken = true;
            in_verdict = false;
        } else if trimmed.starts_with(VERDICT_LABEL) {
            // A label with an answer on its line, or with the answer under it: the copy keeps the empty label only.
            taken |= trimmed != VERDICT_LABEL;
            copy.push_str(VERDICT_LABEL);
            copy.push_str(ending);
            in_verdict = true;
        } else if in_verdict && !trimmed.is_empty() && !trimmed.starts_with("**") && !trimmed.starts_with('#') {
            taken = true;
        } else {
            // A blank line, a label or a heading ends the verdict's body.
            in_verdict = false;
            copy.push_str(piece);
        }
    }
    (copy, taken)
}

/// What [`set_aside_stray`] did with any file already at the target questions path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SetAside {
    /// No file existed at the questions path.
    Empty,
    /// The existing file already held the exact text about to be written.
    Same,
    /// A different existing file was renamed to this set-aside path.
    Moved(PathBuf),
}

/// Why a stray questions file could not be inspected or moved aside.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SetAsideError {
    /// Reading the existing questions file failed.
    #[error("cannot read questions file {path:?}")]
    Read {
        /// The path that could not be read.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// Checking whether a candidate set-aside path already exists failed.
    #[error("cannot inspect set-aside path {path:?}")]
    Probe {
        /// The candidate set-aside path.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// Renaming the stray questions file to its set-aside path failed.
    #[error("cannot move stray questions file {path:?} aside")]
    Rename {
        /// The stray questions file path.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The records directory of the task, where the stray file is moved, cannot be made.
    #[error("cannot prepare the records of the questions")]
    Records {
        /// Why the records directory could not be made.
        source: RecordsDirectoryError,
    },
    /// All `u32` set-aside copy numbers are already taken.
    #[error("no set-aside copy number left for {path:?}")]
    Exhausted {
        /// The stray questions file path.
        path: PathBuf,
    },
}

/// Moves aside any existing file at `task`'s questions path `number` whose bytes differ from `text`, so the harness
/// never overwrites an agent's questions file.
///
/// # Errors
/// [`SetAsideError`] when reading, probing candidate paths, or renaming fails, or when no copy number remains.
pub(super) async fn set_aside_stray(
    home: &Home,
    task: &TaskId,
    number: NonZeroU32,
    text: &str,
) -> Result<SetAside, SetAsideError> {
    ensure_records(home, task)
        .await
        .map_err(|source| SetAsideError::Records { source })?;
    let path = home.questions_file(task, number);
    let existing = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(SetAside::Empty),
        Err(source) => return Err(SetAsideError::Read { path, source }),
    };
    // Exact byte equality against valid UTF-8 `text`: invalid UTF-8 bytes can never match, so they are moved aside.
    if existing == text.as_bytes() {
        return Ok(SetAside::Same);
    }

    let mut copy = NonZeroU32::MIN;
    let destination = loop {
        let candidate = home.questions_set_aside_file(task, number, copy);
        match tokio::fs::try_exists(&candidate).await {
            Ok(false) => break candidate,
            Ok(true) => {
                copy = copy
                    .checked_add(1)
                    .ok_or_else(|| SetAsideError::Exhausted { path: path.clone() })?;
            }
            Err(source) => {
                return Err(SetAsideError::Probe {
                    path: candidate,
                    source,
                });
            }
        }
    };

    tokio::fs::rename(&path, &destination)
        .await
        .map_err(|source| SetAsideError::Rename { path, source })?;
    let name = format!("questions-{number}.set-aside-{copy}.md");
    log_decision(
        "questions_file_set_aside",
        &task.as_str(),
        &format!("questions-{number}.md -> {name}"),
    );
    Ok(SetAside::Moved(destination))
}

/// Keeps the text of a harness question and when it was asked, so a save written by a team run is refused and restored.
///
/// # Errors
/// [`ReplaceError`] when writing either marker file fails.
pub(super) async fn keep_as_asked(
    home: &Home,
    task: &TaskId,
    number: NonZeroU32,
    text: &str,
    now: Timestamp,
    mode: u32,
) -> Result<(), ReplaceError> {
    // The text as asked, kept apart: a questions file that a run of the team answered itself is put back from it.
    ensure_records(home, task).await.map_err(|error| match error {
        RecordsDirectoryError::Create { path, source } => ReplaceError::Write { path, source },
    })?;
    let asked_copy = home.questions_asked_file(task, number);
    replace_text_file(&asked_copy, text, mode).await?;
    // From this time on the steps of the runs count against an answer saved in the file.
    let since = home.questions_checked_since_file(task, number);
    replace_text_file(&since, &now.to_string(), mode).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
