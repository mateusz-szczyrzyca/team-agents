//! Reads the harness state for the pages without taking the daemon's lock.

use std::io;
use std::path::{Path, PathBuf};

use tokio::io::AsyncReadExt;

use agent_core::state::{MAX_STATE_BYTES, State};
use agent_runtime::store::Home;

#[cfg(test)]
mod tests;

/// Why the state file could not be read for a page.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StateReadError {
    /// The state file exists but cannot be opened, read or decoded as UTF-8 text.
    #[error("cannot read the state file of the harness")]
    Read {
        /// The state file.
        path: PathBuf,
        /// What the operating system or the text decoder said.
        source: io::Error,
    },
    /// The state file is longer than the limit of a state, so it is not read in full.
    #[error("the state file of the harness is larger than the limit of {max} bytes")]
    TooLarge {
        /// The state file.
        path: PathBuf,
        /// The limit in bytes.
        max: usize,
    },
    /// The blocking task that parses the state file ended without a result.
    #[error("cannot parse the state file of the harness")]
    Parse {
        /// The state file.
        path: PathBuf,
        /// Why the blocking task ended.
        source: tokio::task::JoinError,
    },
    /// The state file is not a state of this version.
    #[error("the state file of the harness is not a valid state")]
    Invalid {
        /// The state file.
        path: PathBuf,
        /// Why the state was refused.
        source: agent_core::state::StateError,
    },
}

/// Reads the state of `home` without writing or locking it; a home with no state file has the empty state, as the
/// daemon's own reading has.
///
/// # Errors
/// [`StateReadError::TooLarge`] when the file is over [`MAX_STATE_BYTES`], [`StateReadError::Read`] when the file
/// cannot be read, [`StateReadError::Invalid`] when it is not a valid state.
pub(crate) async fn read_state(home: &Home) -> Result<State, StateReadError> {
    read_state_within(home, MAX_STATE_BYTES).await
}

/// Reads the state of `home` like [`read_state`], refusing a state file longer than `max` bytes.
///
/// The file is read through a limit of `max + 1` bytes, so a longer file is seen without reading it whole. The JSON is
/// parsed on a blocking thread: a state of tens of megabytes takes long enough to stall the async workers that serve
/// the other pages.
///
/// # Errors
/// [`StateReadError::TooLarge`] when the file is longer than `max`, otherwise as [`read_state`].
pub(crate) async fn read_state_within(home: &Home, max: usize) -> Result<State, StateReadError> {
    let path = home.state_file();
    let text = match read_bounded(&path, max).await {
        Ok(Some(text)) => text,
        // No state file is the specified start of a new home.
        Ok(None) => return Ok(State::new()),
        Err(error) => return Err(error.into_state_error(path, max)),
    };
    let parsed = tokio::task::spawn_blocking(move || State::from_json(&text)).await;
    match parsed {
        Ok(Ok(state)) => Ok(state),
        Ok(Err(source)) => Err(StateReadError::Invalid { path, source }),
        // The parse task only ends by a panic or a cancellation: the page cannot say more than that it failed.
        Err(source) => Err(StateReadError::Parse { path, source }),
    }
}

/// Why the bounded read of a state file failed, before the file is known to be a state.
enum BoundedReadError {
    /// The file is longer than the limit.
    TooLarge,
    /// The file cannot be opened, read or decoded as UTF-8.
    Io(io::Error),
}

impl BoundedReadError {
    /// The page error for a failed read of the state file at `path` with the limit `max`.
    fn into_state_error(self, path: PathBuf, max: usize) -> StateReadError {
        match self {
            Self::TooLarge => StateReadError::TooLarge { path, max },
            Self::Io(source) => StateReadError::Read { path, source },
        }
    }
}

/// The text of the file at `path`, at most `max` bytes long; `None` when there is no such file.
async fn read_bounded(path: &Path, max: usize) -> Result<Option<String>, BoundedReadError> {
    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(BoundedReadError::Io(source)),
    };
    let limit = u64::try_from(max).map_or(u64::MAX, |max| max.saturating_add(1));
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .await
        .map_err(BoundedReadError::Io)?;
    if bytes.len() > max {
        return Err(BoundedReadError::TooLarge);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|source| BoundedReadError::Io(io::Error::new(io::ErrorKind::InvalidData, source)))
}
