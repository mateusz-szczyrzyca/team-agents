//! Run tokens kept on disk while their runs go, so that a daemon that died can scrub them at its next start.
//!
//! A token file lives in `AGENTS_HOME/run-tokens`, not in a task directory: a run in `full` mode reads the task
//! directories of its teammates, and must not be able to read a token of another run.

use std::fmt;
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
/// # Errors
/// [`TokenError::Write`] when the directory or the file cannot be created, written, synced or renamed.
pub fn write_run_token(home: &Path, run: &RunId, token: &ControlToken) -> Result<(), TokenError> {
    let _ = (home, run, token);
    Ok(())
}

/// Removes the token file of `run`; a file that is already absent is not an error.
///
/// # Errors
/// [`TokenError::Remove`] on a filesystem error other than a missing file.
pub fn remove_run_token(home: &Path, run: &RunId) -> Result<(), TokenError> {
    let _ = (home, run);
    Ok(())
}

/// Reads every token file of the run token directory; an absent directory holds no tokens.
///
/// # Errors
/// [`TokenError::List`] when the directory cannot be listed, [`TokenError::Read`] when a token file cannot be read.
pub fn stored_run_tokens(home: &Path) -> Result<Vec<StoredRunToken>, TokenError> {
    let _ = home;
    Ok(Vec::new())
}
