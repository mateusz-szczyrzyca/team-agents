//! The lock that keeps a run's token file from changing while `agent debug` reads the run files.
//!
//! `agent debug` runs in the `agent` command's own process, not in the daemon, so the lock is a `flock` shared across
//! processes. It is taken on the `AGENTS_HOME` directory itself: the lock creates no file in the home, which a debug
//! bundle must leave as it found it. The daemon holds it around each token file's creation and removal; `agent debug`
//! holds it from its first read of the tokens until its bundle is written. A run that starts during a collection
//! therefore waits for it and gets no token, and no output, until the bundle is written.

use std::fs::File;
use std::path::Path;

use super::TokenError;

#[cfg(test)]
mod tests;

/// An exclusive lock on the run tokens of one `AGENTS_HOME`; it is released when the value is dropped.
#[derive(Debug)]
#[must_use = "the lock is held only while this value lives"]
pub struct RunTokenLock {
    /// The open home directory: its `flock` ends when the descriptor is closed.
    _home: File,
}

/// Takes the run-token lock of `home`, waiting while another holder has it. Call it on a blocking thread.
///
/// # Errors
/// [`TokenError::Lock`] when the home directory cannot be opened or locked.
pub fn acquire_run_token_lock(home: &Path) -> Result<RunTokenLock, TokenError> {
    let directory = File::open(home).map_err(|source| TokenError::Lock {
        path: home.to_owned(),
        source,
    })?;
    // The flock belongs to this open descriptor: the kernel releases it when the descriptor closes, even if the holder dies.
    rustix::fs::flock(&directory, rustix::fs::FlockOperation::LockExclusive).map_err(|errno| TokenError::Lock {
        path: home.to_owned(),
        source: errno.into(),
    })?;
    Ok(RunTokenLock { _home: directory })
}
