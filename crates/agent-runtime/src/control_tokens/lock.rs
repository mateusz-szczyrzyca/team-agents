//! The lock that keeps a run's token file from changing while `agent debug` reads the run files.
//!
//! `agent debug` runs in the `agent` command's own process, not in the daemon, so the lock is a `flock` on a file
//! beside the token directory: it is taken across processes. The daemon holds it around each token file's creation and
//! removal; `agent debug` holds it from its first read of the tokens until its bundle is written. A run that starts
//! during a collection therefore waits for it and gets no token, and no output, until the bundle is written.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::TokenError;
use super::stored::FILE_MODE;

#[cfg(test)]
mod tests;

/// File beside the token directory whose `flock` serialises the token files and the debug collection.
pub const LOCK_FILE: &str = "run-tokens.lock";

/// An exclusive lock on the run tokens of one AGENTS_HOME; it is released when the value is dropped.
#[derive(Debug)]
#[must_use = "the lock is held only while this value lives"]
pub struct RunTokenLock {
    /// The open lock file: its `flock` ends when the file is closed.
    _file: File,
}

/// Takes the run-token lock of `home`, waiting while another holder has it. Call it on a blocking thread.
///
/// # Errors
/// [`TokenError::Lock`] when the lock file cannot be opened or locked.
pub fn acquire_run_token_lock(home: &Path) -> Result<RunTokenLock, TokenError> {
    let path = lock_path(home);
    let file = open_lock_file(&path)?;
    // The flock belongs to this open file: the kernel releases it when the file closes, even if the holder dies.
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive).map_err(|errno| TokenError::Lock {
        path,
        source: errno.into(),
    })?;
    Ok(RunTokenLock { _file: file })
}

/// Path of the lock file of `home`.
pub fn lock_path(home: &Path) -> PathBuf {
    home.join(LOCK_FILE)
}

/// Opens the lock file, creating it with mode `0600` when it is absent.
///
/// # Errors
/// [`TokenError::Lock`] when the file cannot be opened.
fn open_lock_file(path: &Path) -> Result<File, TokenError> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(FILE_MODE)
        .open(path)
        .map_err(|source| TokenError::Lock {
            path: path.to_owned(),
            source,
        })
}
