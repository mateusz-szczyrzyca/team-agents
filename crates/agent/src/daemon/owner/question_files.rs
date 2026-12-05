//! Setting aside stray questions files before the harness writes its own question at the same number.

use std::io;
use std::num::NonZeroU32;
use std::path::PathBuf;

use agent_core::ids::TaskId;
use agent_core::state::Timestamp;
use agent_runtime::history::log_decision;
use agent_runtime::store::Home;
use agent_runtime::text_file::{ReplaceError, replace_text_file};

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
    let asked_copy = home.questions_asked_file(task, number);
    replace_text_file(&asked_copy, text, mode).await?;
    // From this time on the steps of the runs count against an answer saved in the file.
    let since = home.questions_checked_since_file(task, number);
    replace_text_file(&since, &now.to_string(), mode).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
