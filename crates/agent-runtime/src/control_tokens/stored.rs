//! Run tokens kept on disk while their runs go, so that a daemon that died can scrub them at its next start.
//!
//! A token file lives in `AGENTS_HOME/run-tokens`, not in a task directory: a run in `full` mode reads the task
//! directories of its teammates, and must not be able to read a token of another run.

use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::ids::RunId;
use agent_core::protocol::ControlToken;

use super::scrub::ScrubError;
use super::{TokenError, scrub_file};

#[cfg(test)]
mod tests;

/// Name of the directory under `AGENTS_HOME` that holds one token file per live run.
pub const RUN_TOKENS_DIR: &str = "run-tokens";

/// Mode of the token directory: only the owner may list or enter it.
pub(crate) const DIR_MODE: u32 = 0o700;

/// Mode of a token file: only the owner may read it.
pub(crate) const FILE_MODE: u32 = 0o600;

/// Extension of a token file's name; any other name in the directory is not a token.
pub(crate) const TOKEN_EXTENSION: &str = "token";

/// A token file read back from the directory, with the run it belongs to.
#[derive(Clone)]
pub struct StoredRunToken {
    /// Name of the run, as in its run directory. Listing parses it as a [`RunId`] first, so only a valid run name is held.
    run: String,
    /// The token the file holds.
    token: ControlToken,
    /// The file that holds the token.
    path: PathBuf,
}

impl StoredRunToken {
    /// The name of the run the token belongs to.
    #[must_use]
    pub fn run(&self) -> &str {
        &self.run
    }

    /// The token itself; the caller must not log or show it.
    #[must_use]
    pub fn token(&self) -> &ControlToken {
        &self.token
    }

    /// The file that holds the token.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl fmt::Debug for StoredRunToken {
    /// Shows the run and the file, never the token.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredRunToken")
            .field("run", &self.run)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// The directory of the run tokens under `home`.
#[must_use]
pub fn run_token_dir(home: &Path) -> PathBuf {
    home.join(RUN_TOKENS_DIR)
}

/// Writes the token of `run` to its file, atomically, before the run's CLI starts.
///
/// The directory is created with mode `0700` when it is absent. The file is written through a temporary file that is
/// renamed over the old one, so a reader sees either no token or the whole token.
///
/// # Errors
/// [`TokenError::Lock`] when the run-token lock cannot be taken, [`TokenError::Write`] when the directory or the file
/// cannot be created, written, synced or renamed.
pub fn write_run_token(home: &Path, run: &RunId, token: &ControlToken) -> Result<(), TokenError> {
    // Held until the file is written: a debug collection that holds the lock reads a fixed set of tokens.
    let _lock = super::lock::acquire_run_token_lock(home)?;
    let dir = run_token_dir(home);
    let path = token_path(&dir, run.as_str());
    let write = || -> io::Result<()> {
        match std::fs::DirBuilder::new().mode(DIR_MODE).create(&dir) {
            Ok(()) => {}
            // An existing directory is the normal case; its mode is set below in every case.
            Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {}
            Err(source) => return Err(source),
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(DIR_MODE))?;
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(FILE_MODE))?;
        file.write_all(token.expose().as_bytes())?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(&path).map_err(|failed| failed.error)?;
        std::fs::File::open(&dir)?.sync_all()
    };
    write().map_err(|source| TokenError::Write {
        path: token_path(&run_token_dir(home), run.as_str()),
        source,
    })
}

/// Removes the token file of `run`; a file that is already absent is not an error.
///
/// # Errors
/// [`TokenError::Lock`] when the run-token lock cannot be taken, [`TokenError::Remove`] on a filesystem error other than
/// a missing file.
pub fn remove_run_token(home: &Path, run: &RunId) -> Result<(), TokenError> {
    let _lock = super::lock::acquire_run_token_lock(home)?;
    let path = token_path(&run_token_dir(home), run.as_str());
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(TokenError::Remove { path, source }),
    }
}

/// Reads every token file of the run token directory; an absent directory holds no tokens. A name that does not end
/// in `.token` is not a token and is skipped, so a half-written temporary file cannot be mistaken for one.
///
/// # Errors
/// [`TokenError::List`] when the directory cannot be listed, [`TokenError::Read`] when a token file cannot be read.
pub fn stored_run_tokens(home: &Path) -> Result<Vec<StoredRunToken>, TokenError> {
    let dir = run_token_dir(home);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(TokenError::List { path: dir, source }),
    };
    let mut stored = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| TokenError::List {
            path: dir.clone(),
            source,
        })?;
        let path = entry.path();
        if path.extension() != Some(OsStr::new(TOKEN_EXTENSION)) {
            continue;
        }
        let run = path
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| TokenError::List {
                path: path.clone(),
                source: io::Error::new(io::ErrorKind::InvalidData, "a token file name is not UTF-8"),
            })?
            .to_owned();
        if RunId::from_str(&run).is_err() {
            // A file named like a token but not after a run is left alone: it is not one of this daemon's files.
            tracing::warn!(
                event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                file = ?path,
                "a file of the run tokens does not name a run: it is left alone"
            );
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(|source| TokenError::Read {
            path: path.clone(),
            source,
        })?;
        stored.push(StoredRunToken {
            run,
            token: ControlToken::new(text),
            path,
        });
    }
    Ok(stored)
}

/// The file of the token of the run named `run` inside `dir`.
fn token_path(dir: &Path, run: &str) -> PathBuf {
    dir.join(format!("{run}.{TOKEN_EXTENSION}"))
}

/// What the daemon's start did with the token file of one run that it found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RunTokenRecovery {
    /// The files of the run were cleaned of the token, and the token file was removed.
    Scrubbed,
    /// The token file stays for the next start: a file of the run could not be cleaned, or the token file could not
    /// be removed. A warning has been logged with the cause.
    Kept,
    /// No run directory has the run's name: the token file was removed, there is nothing to clean.
    NoRun,
}

/// The outcome of the recovery for the token file of one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredRunToken {
    /// Name of the run whose token file was found.
    run: String,
    /// What was done with the token file.
    outcome: RunTokenRecovery,
}

impl RecoveredRunToken {
    /// The name of the run whose token file was found.
    #[must_use]
    pub fn run(&self) -> &str {
        &self.run
    }

    /// What was done with the token file.
    #[must_use]
    pub fn outcome(&self) -> RunTokenRecovery {
        self.outcome
    }
}

/// Cleans the files of every run that the token files of `home` name, after a daemon that died while those runs went:
/// the token is found in each file of the run and replaced by the marker, then the token file is removed. A file that
/// cannot be cleaned keeps its token file for the next start. A token file whose run directory is gone is removed.
///
/// Call on a blocking thread, before any run can start.
///
/// # Errors
/// [`TokenError::List`] or [`TokenError::Read`] when the token files cannot be listed or read: no token file was
/// changed then.
pub fn recover_run_tokens(home: &Path) -> Result<Vec<RecoveredRunToken>, TokenError> {
    let mut recovered = Vec::new();
    for stored in stored_run_tokens(home)? {
        let outcome = recover_one(home, &stored)?;
        recovered.push(RecoveredRunToken {
            run: stored.run().to_owned(),
            outcome,
        });
    }
    Ok(recovered)
}

/// Cleans the files of the run of `stored` and removes its token file, or removes the token file when the run has no
/// directory. The outcome says what happened; a failure to clean is logged, the token file then stays.
fn recover_one(home: &Path, stored: &StoredRunToken) -> Result<RunTokenRecovery, TokenError> {
    let Some(run_dir) = find_run_dir(home, stored.run())? else {
        remove_token_file(stored.path()).map_err(|source| TokenError::Remove {
            path: stored.path().to_owned(),
            source,
        })?;
        return Ok(RunTokenRecovery::NoRun);
    };
    if !scrub_files(&crate::run::token_bearing_files(&run_dir), stored.token()) {
        return Ok(RunTokenRecovery::Kept);
    }
    match remove_token_file(stored.path()) {
        Ok(()) => Ok(RunTokenRecovery::Scrubbed),
        Err(source) => {
            tracing::warn!(
                event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                run = stored.run(),
                error = %source,
                "the token file of a run could not be removed after its files were cleaned"
            );
            Ok(RunTokenRecovery::Kept)
        }
    }
}

/// Removes a token file; a file that is already absent is not an error.
fn remove_token_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(source),
    }
}

/// Replaces the token in each of `files` with the marker. A file that does not exist has nothing to clean. Returns
/// whether every file is known to be clean; a failure is logged with the file and its cause.
pub(crate) fn scrub_files(files: &[PathBuf], token: &ControlToken) -> bool {
    let mut clean = true;
    for path in files {
        let result = match scrub_file(path, token) {
            Ok(_) => Ok(()),
            Err(ScrubError::Read { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            clean = false;
            tracing::warn!(
                event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
                file = ?path,
                error = %error,
                "a file of a run could not be cleaned of its token"
            );
        }
    }
    clean
}

/// The directory of the run named `run` under any task of `home`, or `None` when no task has one. The tasks are
/// listed, not parsed: a run directory is found by its name alone.
fn find_run_dir(home: &Path, run: &str) -> Result<Option<PathBuf>, TokenError> {
    let tasks = home.join(crate::store::TASKS_DIR);
    let entries = match std::fs::read_dir(&tasks) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(TokenError::List { path: tasks, source }),
    };
    for entry in entries {
        let entry = entry.map_err(|source| TokenError::List {
            path: tasks.clone(),
            source,
        })?;
        let candidate = entry.path().join(crate::store::RUNS_DIR).join(run);
        let is_dir = match std::fs::metadata(&candidate) {
            Ok(metadata) => metadata.is_dir(),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => false,
            Err(source) => {
                return Err(TokenError::List {
                    path: candidate,
                    source,
                });
            }
        };
        if is_dir {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}
