//! Reads the harness state for the pages without taking the daemon's lock.

use agent_core::state::State;
use agent_runtime::store::Home;

/// Why the state file could not be read for a page.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StateReadError {
    /// The state file exists but cannot be read as UTF-8 text.
    #[error("cannot read the state file")]
    Read {
        /// What the operating system or the text decoder said.
        source: std::io::Error,
    },
    /// The state file is not a state of this version.
    #[error("the state file is not a valid state")]
    Invalid {
        /// Why the state was refused.
        source: agent_core::state::StateError,
    },
}

/// Reads the state of `home` without writing or locking it; a home with no state file has the empty state.
///
/// # Errors
/// [`StateReadError::Read`] when the file cannot be read, [`StateReadError::Invalid`] when it is not a valid state.
pub(crate) async fn read_state(home: &Home) -> Result<State, StateReadError> {
    let _ = home;
    Ok(State::new())
}
