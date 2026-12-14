//! Setting aside stray questions files before the harness writes its own question at the same number.

use std::io;
use std::num::NonZeroU32;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use agent_core::ids::TaskId;
use agent_core::questions::{ParseError, QuestionsFile};
use agent_core::state::Timestamp;
use agent_runtime::history::log_decision;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::store::Home;
use agent_runtime::text_file::{ReplaceError, create_new_text_file, replace_text_file};

use crate::daemon::questions::{self, TextError};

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
    /// A questions file of the task's directory is not a plain file (a link or a directory): it is not moved, since the
    /// records would keep a name that a run can write.
    #[error("the questions file {path:?} is not a plain file: it is not moved into the records")]
    NotPlainFile {
        /// The file in the task's directory.
        path: PathBuf,
    },
    /// A file of the records, the copy or its published marker, cannot be read.
    #[error("cannot read the questions file {path:?} in the records")]
    Read {
        /// The file that could not be read.
        path: PathBuf,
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
    /// A copy of the questions in the records that no question was asked for cannot be removed.
    #[error("cannot remove the unasked questions file {path:?} from the records")]
    Remove {
        /// The questions file in the records.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
}

/// Why the copy of a run's questions that the human answers cannot be made from the run's text.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CopyError {
    /// The text the run wrote is not a questions file.
    #[error("the questions file is not valid")]
    Parse {
        /// Why the text is not a questions file.
        source: ParseError,
    },
    /// The instructions of the questions file cannot be written.
    #[error("the instructions of the questions file cannot be made")]
    Instructions {
        /// Why the instructions cannot be rendered.
        source: TextError,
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
        .map_err(|source| RecordsDirectoryError::Create {
            path: directory,
            source,
        })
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
        move_one(&home.task_dir(task).join(&name), &home.records_dir(task).join(&name)).await?;
    }
    Ok(())
}

/// Moves one file of a task's directory to its target in the records. A file with one name is linked into place and
/// its old name removed, so nothing else names it. A file with another name too is copied into a file of its own, which
/// the records own: the other name keeps the old file, which no longer answers for the record. A link or a directory is
/// refused. A file that is absent, or whose target exists, is left as it is.
///
/// # Errors
/// [`RecordsError`] when the file cannot be looked at, copied, linked or removed, or is not a plain file.
async fn move_one(from: &Path, to: &Path) -> Result<(), RecordsError> {
    let metadata = match tokio::fs::symlink_metadata(from).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(RecordsError::Move {
                from: from.to_path_buf(),
                to: to.to_path_buf(),
                source,
            });
        }
    };
    if !metadata.is_file() {
        return Err(RecordsError::NotPlainFile {
            path: from.to_path_buf(),
        });
    }
    if metadata.nlink() == 1 {
        match tokio::fs::hard_link(from, to).await {
            Ok(()) => {}
            // The records already hold a file of that name: the file in the task's directory is not touched.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
            Err(source) => {
                return Err(RecordsError::Move {
                    from: from.to_path_buf(),
                    to: to.to_path_buf(),
                    source,
                });
            }
        }
    } else {
        let text = tokio::fs::read_to_string(from)
            .await
            .map_err(|source| RecordsError::Move {
                from: from.to_path_buf(),
                to: to.to_path_buf(),
                source,
            })?;
        match create_new_text_file(to, &text, metadata.permissions().mode() & 0o777).await {
            Ok(()) => {}
            Err(ReplaceError::Write { source, .. }) if source.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
            Err(source) => {
                return Err(RecordsError::Write {
                    path: to.to_path_buf(),
                    source,
                });
            }
        }
    }
    tokio::fs::remove_file(from).await.map_err(|source| RecordsError::Move {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        source,
    })
}

/// The text of the copy the human answers, made from the text `run_text` of a run's questions file: the run's answers
/// are left out and the daemon's instructions are in it. It is what is published as the first copy of the questions.
///
/// # Errors
/// [`CopyError::Parse`] when the text is not a questions file, [`CopyError::Instructions`] when the instructions cannot
/// be rendered.
pub(super) fn human_copy(run_text: &str, texts: &QuestionsPrompts, task: &TaskId) -> Result<String, CopyError> {
    let (copy, _) = without_run_answers(run_text);
    let file = QuestionsFile::parse(&copy).map_err(|source| CopyError::Parse { source })?;
    harness_copy(&file, texts, task)
}

/// The text of a questions file the harness wrote itself, with the daemon's instructions in it.
///
/// # Errors
/// [`CopyError::Instructions`] when the instructions cannot be rendered.
pub(super) fn harness_copy(file: &QuestionsFile, texts: &QuestionsPrompts, task: &TaskId) -> Result<String, CopyError> {
    let prepared =
        questions::with_instructions(file, texts, task).map_err(|source| CopyError::Instructions { source })?;
    Ok(prepared.render())
}

/// Publishes the copy of the questions a run wrote, `text`, as the questions file number `number` of `task` in the
/// records. A copy that does not exist is written whole and linked in without replacing a file. A copy that exists is
/// refreshed with `text` only while the human has not changed it: the daemon remembers the text it published last (in
/// the published marker), and a copy still equal to it is the daemon's, so it follows the run's last text. A copy the
/// human changed, or answered, is kept: a save of the human is never overwritten. The run's own file is left where the
/// run wrote it.
///
/// # Errors
/// [`RecordsError`] when the records directory, the copy or the published marker cannot be read or written.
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
    let published = home.questions_published_file(task, number);
    let current = match tokio::fs::read(&path).await {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(source) => return Err(RecordsError::Read { path, source }),
    };
    let Some(bytes) = current else {
        match create_new_text_file(&path, text, mode).await {
            Ok(()) => {}
            // A copy made meanwhile is the one of that writer: it is kept as it is.
            Err(ReplaceError::Write { source, .. }) if source.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
            Err(source) => return Err(RecordsError::Write { path, source }),
        }
        return replace_text_file(&published, text, mode)
            .await
            .map_err(|source| RecordsError::Write {
                path: published,
                source,
            });
    };
    if bytes == text.as_bytes() {
        return Ok(());
    }
    let last_published = match tokio::fs::read(&published).await {
        Ok(published_bytes) => published_bytes,
        // No published marker: the copy is not the daemon's any more, so the human's copy is kept.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(RecordsError::Read {
                path: published,
                source,
            });
        }
    };
    if last_published != bytes {
        return Ok(());
    }
    replace_text_file(&path, text, mode)
        .await
        .map_err(|source| RecordsError::Write {
            path: path.clone(),
            source,
        })?;
    replace_text_file(&published, text, mode)
        .await
        .map_err(|source| RecordsError::Write {
            path: published,
            source,
        })
}

/// Sets aside the run's own questions file, `number` of `task`, once its questions are in the records: the file is
/// renamed to the first free set-aside name in the task's directory, so the next question of the task starts from the
/// records. An absent file is nothing to set aside.
///
/// # Errors
/// [`RecordsError`] when the names cannot be looked at or the file cannot be renamed.
pub(super) async fn set_aside_run_file(home: &Home, task: &TaskId, number: NonZeroU32) -> Result<(), RecordsError> {
    let from = home.run_questions_file(task, number);
    let mut copy = NonZeroU32::MIN;
    loop {
        let to = home.run_questions_set_aside_file(task, number, copy);
        match tokio::fs::try_exists(&to).await {
            Ok(false) => break,
            Ok(true) => {
                copy = copy.checked_add(1).ok_or_else(|| RecordsError::Move {
                    from: from.clone(),
                    to: to.clone(),
                    source: io::Error::other("no set-aside name left"),
                })?;
            }
            Err(source) => return Err(RecordsError::Move { from, to, source }),
        }
    }
    let to = home.run_questions_set_aside_file(task, number, copy);
    match tokio::fs::rename(&from, &to).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(RecordsError::Move { from, to, source }),
    }
}

/// Removes the copy of the questions number `number` of `task` from the records when the harness did not write it and no
/// question was asked for it: a copy published by a run that did not ask is stale and must not answer the question the
/// next run asks. A question the harness wrote keeps its copy: the harness keeps the text it asked (its asked copy) right
/// after it writes the file.
///
/// # Errors
/// [`RecordsError`] when the copy or the asked copy cannot be looked at, or the copy exists and cannot be removed.
pub(super) async fn clear_unasked_copy(home: &Home, task: &TaskId, number: NonZeroU32) -> Result<(), RecordsError> {
    let asked = home.questions_asked_file(task, number);
    let kept = tokio::fs::try_exists(&asked)
        .await
        .map_err(|source| RecordsError::Remove { path: asked, source })?;
    if kept {
        return Ok(());
    }
    let path = home.questions_file(task, number);
    match tokio::fs::remove_file(&path).await {
        Ok(()) => Ok(()),
        // Nothing was published for the question: nothing to clear.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(RecordsError::Remove { path, source }),
    }
}

/// The label of a verdict, as the questions file writes it; the copy of a run's questions keeps it empty.
const VERDICT_LABEL: &str = "**Verdict:**";

/// The marker that says a questions file is answered, as the human writes it on its last line.
const ANSWERED_MARKER: &str = "**ANSWERED**";

/// The text of a questions file as a run wrote it, without the answers the run put in it, and whether any were taken
/// out. The answer is found by the parser, so every spelling it accepts is taken: the copy the human answers starts
/// unanswered, whatever the run wrote. The lines of the run's text are kept where they are; when a line-wise removal
/// would leave an answer the parser still reads, the copy is the parsed file with its answers cleared. A text that is
/// not a questions file has nothing taken out of it here; [`human_copy`] refuses it and says why.
pub(super) fn without_run_answers(text: &str) -> (String, bool) {
    let Ok(file) = QuestionsFile::parse(text) else {
        return (text.to_owned(), false);
    };
    let (cleared, taken) = file.without_answers();
    if !taken {
        return (text.to_owned(), false);
    }
    let kept = strip_answer_lines(text);
    let holds_answer = !QuestionsFile::parse(&kept)
        .is_ok_and(|copy| !copy.is_answered() && copy.entries().iter().all(|entry| entry.verdict().is_none()));
    if holds_answer {
        (cleared.render(), true)
    } else {
        (kept, true)
    }
}

/// The lines of a run's questions text with its answers taken out, line by line: a `**Verdict:**`'s answer, and the lines
/// that continue it, are removed, and the `**ANSWERED**` marker is dropped. The other lines are kept as written.
fn strip_answer_lines(text: &str) -> String {
    let mut copy = String::with_capacity(text.len());
    // Whether the lines being read are the body of a verdict, which runs until a blank line or the next label.
    let mut in_verdict = false;
    for piece in text.split_inclusive('\n') {
        let body_len = piece.trim_end_matches(['\n', '\r']).len();
        // `\n` and `\r` are one byte each, so the cut is on a character boundary and the else arm is not reached.
        let Some((body, ending)) = piece.split_at_checked(body_len) else {
            copy.push_str(piece);
            continue;
        };
        let trimmed = body.trim();
        if trimmed == ANSWERED_MARKER {
            in_verdict = false;
        } else if trimmed.starts_with(VERDICT_LABEL) {
            // The copy keeps the empty label only; an answer under it or on its line is left out.
            copy.push_str(VERDICT_LABEL);
            copy.push_str(ending);
            in_verdict = true;
        } else if in_verdict && !trimmed.is_empty() && !trimmed.starts_with("**") && !trimmed.starts_with('#') {
            // The body of the verdict: left out.
        } else {
            // A blank line, a label or a heading ends the verdict's body.
            in_verdict = false;
            copy.push_str(piece);
        }
    }
    copy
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
