//! Setting aside stray questions files before the harness writes its own question at the same number.

use std::io::{self, Write};
use std::num::NonZeroU32;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::questions::{ParseError, QuestionsFile};
use agent_core::state::Timestamp;
use agent_runtime::history::log_decision;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::store::Home;
use agent_runtime::text_file::{ReplaceError, create_new_text_file, replace_text_file};

use crate::daemon::questions::{self, TextError};

/// Failure to create a task's human-answer records directory.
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

/// Failure to migrate, publish or remove a task's human questions.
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
    /// Refuses a non-regular legacy file, which could retain a writable path into the records.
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

/// Migrates legacy questions and their markers into the records; absent files and existing targets are left alone.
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

/// Migrates one plain file without replacing a target; hard-linked sources get fresh inodes, unshared ones a rename.
///
/// # Errors
/// [`RecordsError`] when the file cannot be looked at, copied, renamed or removed, or is not a plain file.
async fn move_one(from: &Path, to: &Path) -> Result<(), RecordsError> {
    let move_error = |source| RecordsError::Move {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        source,
    };
    let metadata = match tokio::fs::symlink_metadata(from).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(move_error(source)),
    };
    if !metadata.is_file() {
        return Err(RecordsError::NotPlainFile {
            path: from.to_path_buf(),
        });
    }
    if metadata.nlink() == 1 {
        return match rustix::fs::renameat_with(
            rustix::fs::CWD,
            from,
            rustix::fs::CWD,
            to,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => Ok(()),
            // A human's existing record wins, including when it appeared after the metadata check.
            Err(error) if error == rustix::io::Errno::EXIST => Ok(()),
            Err(source) => Err(move_error(source.into())),
        };
    }
    let text = tokio::fs::read_to_string(from).await.map_err(move_error)?;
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
    tokio::fs::remove_file(from).await.map_err(move_error)
}

/// Makes the first human copy from run text, removing run answers and adding daemon instructions.
///
/// # Errors
/// [`CopyError`] when questions cannot be parsed or instructions rendered.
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

/// A refreshed questions text written to a temporary file in the records directory, ready to exchange with the copy.
#[derive(Debug)]
struct Staged {
    /// Temporary file path in the same directory as the copy.
    path: PathBuf,
}

/// Outcome of exchanging a staged refresh file with the human's questions copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Swap {
    /// The copy still held the daemon's last publication and now holds the run's new text.
    Refreshed,
    /// The human saved the copy meanwhile, so the human's file was swapped back into place.
    KeptHumanSave,
}

/// Writes `text` to a new temporary file in the same directory as `path`, sets `mode`, syncs it and keeps it.
///
/// # Errors
/// [`RecordsError::Write`] when the temporary file cannot be created, written, synced or kept.
async fn stage_refresh(path: &Path, text: &str, mode: u32) -> Result<Staged, RecordsError> {
    let target = path.to_path_buf();
    let text = text.to_owned();
    let staged = tokio::task::spawn_blocking(move || {
        let directory = target
            .parent()
            .ok_or_else(|| ReplaceError::NoDirectory { path: target.clone() })?;
        let write_error = |source| ReplaceError::Write {
            path: target.clone(),
            source,
        };
        let mut file = tempfile::NamedTempFile::new_in(directory).map_err(write_error)?;
        file.write_all(text.as_bytes()).map_err(write_error)?;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(write_error)?;
        file.as_file().sync_all().map_err(write_error)?;
        let (_, temp_path) = file.keep().map_err(|failed| write_error(failed.error))?;
        Ok(Staged { path: temp_path })
    })
    .await
    .map_err(|source| RecordsError::Write {
        path: path.to_path_buf(),
        source: ReplaceError::Worker {
            path: path.to_path_buf(),
            source,
        },
    })?;
    staged.map_err(|source| RecordsError::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// Exchanges `staged` with `path` atomically and swaps back if the copy no longer matches `last_published`.
///
/// The exchange, read, conditional swap-back and temporary-file removal all run synchronously inside a single blocking
/// task so future cancellation cannot leave the files swapped (CON-1, CON-6).
///
/// Remaining limit: a write through a file descriptor opened before the first exchange and made after the read of the
/// swapped-out file lands in the removed file.
///
/// # Errors
/// [`RecordsError::Write`] when an exchange fails or the blocking task fails, [`RecordsError::Read`] when the
/// swapped-out file cannot be read, or [`RecordsError::Remove`] when the temporary file cannot be removed.
async fn swap_refresh(staged: Staged, path: &Path, last_published: &[u8]) -> Result<Swap, RecordsError> {
    let copy_path = path.to_path_buf();
    let expected = last_published.to_vec();
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    let outcome = tokio::task::spawn_blocking(move || {
        tracing::dispatcher::with_default(&dispatch, || swap_refresh_blocking(staged, &copy_path, &expected))
    })
    .await
    .map_err(|source| RecordsError::Write {
        path: path.to_path_buf(),
        source: ReplaceError::Worker {
            path: path.to_path_buf(),
            source,
        },
    })??;
    if outcome == Swap::KeptHumanSave {
        tracing::warn!(
            event = LogEvent::QuestionsFileInvalid.as_str(),
            path = %path.display(),
            "the human saved the questions copy during a refresh; kept the human's file"
        );
    }
    Ok(outcome)
}

/// Performs the atomic exchange, comparison, conditional restore and temporary-file removal synchronously.
fn swap_refresh_blocking(staged: Staged, path: &Path, last_published: &[u8]) -> Result<Swap, RecordsError> {
    let exchange_error = |source: rustix::io::Errno| RecordsError::Write {
        path: path.to_path_buf(),
        source: ReplaceError::Write {
            path: path.to_path_buf(),
            source: source.into(),
        },
    };
    if let Err(source) = rustix::fs::renameat_with(
        rustix::fs::CWD,
        &staged.path,
        rustix::fs::CWD,
        path,
        rustix::fs::RenameFlags::EXCHANGE,
    ) {
        // Best-effort cleanup of the staged temporary file while returning the exchange failure.
        if let Err(remove_error) = std::fs::remove_file(&staged.path) {
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                path = %staged.path.display(),
                error = %remove_error,
                "staged questions refresh file could not be removed after exchange failure"
            );
        }
        return Err(exchange_error(source));
    }
    let previous = match std::fs::read(&staged.path) {
        Ok(bytes) => bytes,
        Err(source) => {
            // Restore the original entry before returning the read failure so a human save is not stranded.
            if let Err(restore_error) = rustix::fs::renameat_with(
                rustix::fs::CWD,
                &staged.path,
                rustix::fs::CWD,
                path,
                rustix::fs::RenameFlags::EXCHANGE,
            ) {
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    path = %path.display(),
                    error = %io::Error::from(restore_error),
                    "questions copy could not be restored after read failure"
                );
            } else if let Err(remove_error) = std::fs::remove_file(&staged.path) {
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    path = %staged.path.display(),
                    error = %remove_error,
                    "staged questions refresh file could not be removed after restore"
                );
            }
            return Err(RecordsError::Read {
                path: staged.path,
                source,
            });
        }
    };
    if previous == last_published {
        std::fs::remove_file(&staged.path).map_err(|source| RecordsError::Remove {
            path: staged.path,
            source,
        })?;
        return Ok(Swap::Refreshed);
    }
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        &staged.path,
        rustix::fs::CWD,
        path,
        rustix::fs::RenameFlags::EXCHANGE,
    )
    .map_err(exchange_error)?;
    std::fs::remove_file(&staged.path).map_err(|source| RecordsError::Remove {
        path: staged.path,
        source,
    })?;
    Ok(Swap::KeptHumanSave)
}

/// Completes a staged refresh by exchanging the copy and advancing the published marker only when refreshed.
///
/// # Errors
/// [`RecordsError`] when the exchange, read, cleanup or marker write fails.
async fn finish_refresh(
    staged: Staged,
    path: &Path,
    published: &Path,
    last_published: &[u8],
    text: &str,
    mode: u32,
) -> Result<Swap, RecordsError> {
    let outcome = swap_refresh(staged, path, last_published).await?;
    if outcome == Swap::Refreshed {
        replace_text_file(published, text, mode)
            .await
            .map_err(|source| RecordsError::Write {
                path: published.to_path_buf(),
                source,
            })?;
    }
    Ok(outcome)
}

/// Publishes run questions without replacing human edits. An existing copy follows the run only while its bytes match
/// the last publication marker. First publication never replaces a file; the run's source remains in place.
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
        replace_text_file(&published, text, mode)
            .await
            .map_err(|source| RecordsError::Write {
                path: published,
                source,
            })?;
        match create_new_text_file(&path, text, mode).await {
            Ok(()) => {}
            // A copy made meanwhile is the one of that writer: it is kept as it is.
            Err(ReplaceError::Write { source, .. }) if source.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
            Err(source) => return Err(RecordsError::Write { path, source }),
        }
        return Ok(());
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
    let staged = stage_refresh(&path, text, mode).await?;
    match finish_refresh(staged, &path, &published, &last_published, text, mode).await? {
        Swap::Refreshed | Swap::KeptHumanSave => Ok(()),
    }
}

/// Renames a published run source to the first free set-aside name in its task directory. Absence is harmless.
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

/// Removes a stale publication before the next run. An asked marker preserves harness questions at the same number, and
/// a copy that differs from its publication marker is the human's save: it is kept, so that [`take_run_file`] keeps it
/// for the next run and its answer is taken once that run asks (#865).
///
/// # Errors
/// [`RecordsError`] when the copy, the asked copy or the publication marker cannot be looked at, or the copy exists and
/// cannot be removed.
pub(super) async fn clear_unasked_copy(home: &Home, task: &TaskId, number: NonZeroU32) -> Result<(), RecordsError> {
    let asked = home.questions_asked_file(task, number);
    let kept = tokio::fs::try_exists(&asked)
        .await
        .map_err(|source| RecordsError::Remove { path: asked, source })?;
    if kept {
        return Ok(());
    }
    let path = home.questions_file(task, number);
    if saved_by_human(&path, &home.questions_published_file(task, number)).await? {
        return Ok(());
    }
    match tokio::fs::remove_file(&path).await {
        Ok(()) => Ok(()),
        // Nothing was published for the question: nothing to clear.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(RecordsError::Remove { path, source }),
    }
}

/// Whether the copy at `path` was saved by the human: it differs from the daemon's last publication at `published`.
/// With no publication marker the copy is a publication of an earlier version, and with no copy there is nothing to keep.
///
/// # Errors
/// [`RecordsError::Read`] when the marker or the copy exists and cannot be read.
async fn saved_by_human(path: &Path, published: &Path) -> Result<bool, RecordsError> {
    let marker = match tokio::fs::read(published).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(RecordsError::Read {
                path: published.to_path_buf(),
                source,
            });
        }
    };
    match tokio::fs::read(path).await {
        Ok(copy) => Ok(copy != marker),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(RecordsError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// The label of a verdict, as the questions file writes it; the copy of a run's questions keeps it empty.
const VERDICT_LABEL: &str = "**Verdict:**";

/// The marker that says a questions file is answered, as the human writes it on its last line.
const ANSWERED_MARKER: &str = "**ANSWERED**";

/// Removes parser-recognized answers and reports whether any existed. Preserves source formatting when safe, otherwise
/// renders the cleared parsed file. Invalid text remains unchanged for [`human_copy`] to reject.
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

/// Strips canonical verdict bodies and answered markers while retaining the other source lines.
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
