//! Run tokens kept on disk while their runs go, so that a daemon that died can scrub them at its next start.
//!
//! A token file lives in `AGENTS_HOME/run-tokens`, not in a task directory: a run in `full` mode reads the task
//! directories of its teammates, and must not be able to read a token of another run.

use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use agent_core::ids::RunId;
use agent_core::protocol::ControlToken;

use super::TokenError;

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
    /// Name of the run, as in its run directory.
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
/// [`TokenError::Write`] when the directory or the file cannot be created, written, synced or renamed.
pub fn write_run_token(home: &Path, run: &RunId, token: &ControlToken) -> Result<(), TokenError> {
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
/// [`TokenError::Remove`] on a filesystem error other than a missing file.
pub fn remove_run_token(home: &Path, run: &RunId) -> Result<(), TokenError> {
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
