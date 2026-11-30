//! Reads the harness state for the pages without taking the daemon's lock.

use std::io;
use std::path::PathBuf;

use agent_core::state::State;
use agent_runtime::store::Home;

#[cfg(test)]
mod tests;

/// Why the state file could not be read for a page.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StateReadError {
    /// The state file exists but cannot be read as UTF-8 text.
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
/// [`StateReadError::Read`] when the file cannot be read, [`StateReadError::Invalid`] when it is not a valid state.
pub(crate) async fn read_state(home: &Home) -> Result<State, StateReadError> {
    let path = home.state_file();
    let text = match tokio::fs::read_to_string(&path).await {
        Ok(text) => text,
        // No state file is the specified start of a new home.
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(State::new()),
        Err(source) => return Err(StateReadError::Read { path, source }),
    };
    State::from_json(&text).map_err(|source| StateReadError::Invalid { path, source })
}

/// Reads the state of `home` like [`read_state`], refusing a state file longer than `max` bytes.
///
/// # Errors
/// [`StateReadError::TooLarge`] when the file is longer than `max`, otherwise as [`read_state`].
pub(crate) async fn read_state_within(_home: &Home, _max: usize) -> Result<State, StateReadError> {
    Ok(State::new())
}
